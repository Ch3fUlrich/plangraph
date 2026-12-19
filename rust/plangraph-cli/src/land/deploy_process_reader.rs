//! Privileged process reader publication for the landed host deployment.
use super::deploy_host::{release_binary_digest, Sys};
use pg_worker_core::disk_hygiene::HygieneInventory;
use std::{fmt, path::Path};

pub(crate) const READER: &str = "/usr/local/libexec/pg-process-cwds";
const STAGING: &str = "/usr/local/libexec/.pg-process-cwds.";
const CAPABILITY: &str = "cap_sys_ptrace=ep";

#[derive(Debug)]
pub(crate) enum InstallError {
    PrivilegedStaging(String),
    Fatal(String),
}

impl From<String> for InstallError {
    /// Preserve errors that cannot safely defer promotion.
    fn from(error: String) -> Self {
        Self::Fatal(error)
    }
}

impl fmt::Display for InstallError {
    /// Report the failing step through the caller's existing error channel.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PrivilegedStaging(error) | Self::Fatal(error) => f.write_str(error),
        }
    }
}

impl std::error::Error for InstallError {}

/// Require the landed release artifact, root ownership, executable mode and the required capability.
pub(crate) fn artifact_current(sys: &dyn Sys) -> Result<bool, String> {
    let staged = sys.home().join(".local/bin/pg-process-cwds");
    let staged = staged
        .to_str()
        .ok_or("process reader staging path is not UTF-8")?;
    let identical = sys.run(&["cmp", "-s", staged, READER])?.0;
    if !identical {
        return Ok(false);
    }
    metadata_current(sys, READER)
}

/// Assert the artifact pair comes from the verified checkout release and return the reader digest.
pub(super) fn release_digest<'a>(receipt: &'a serde_json::Value, head: &str) -> Option<&'a str> {
    if receipt["status"] != "current" {
        return None;
    }
    // Older readbacks only attest the build. Newer releases may activate an unchanged build.
    let expected_build = match receipt.get("activated_head") {
        None => Some(head),
        Some(activation) if activation.as_str() == Some(head) => None,
        Some(_) => return None,
    };
    let digest = |name: &str| {
        release_binary_digest(receipt, name, expected_build)
            .filter(|hash| crate::runner::download::valid_hash(hash))
    };
    digest("pg-disk-hygiene")?;
    digest("pg-process-cwds")
}

/// Require a root-owned artifact with the declared capability and executable mode.
fn metadata_current(sys: &dyn Sys, path: &str) -> Result<bool, String> {
    let (status, mode) = sys.run(&["stat", "-c", "%u:%g:%a", path])?;
    let (capable, capabilities) = sys.run(&["getcap", path])?;
    Ok(status
        && mode.trim() == "0:0:755"
        && capable
        && capabilities.split_whitespace().last() == Some(CAPABILITY))
}

/// Verify the capability copy against the digest from the same release as disk hygiene.
pub(super) fn published(sys: &dyn Sys, expected: &str) -> Result<bool, String> {
    Ok(digest(sys, READER).is_ok_and(|actual| actual == expected)
        && metadata_current(sys, READER)?
        && probe(sys, READER))
}

/// Verify the installed artifact and its live inventory protocol.
pub(crate) fn current(sys: &dyn Sys) -> Result<bool, String> {
    Ok(artifact_current(sys)? && probe(sys, READER))
}

/// Verify the inventory protocol of a capability-bearing reader.
fn probe(sys: &dyn Sys, path: &str) -> bool {
    sys.run(&[path, "--hygiene-references"])
        .is_ok_and(|(success, rows)| success && HygieneInventory::decode(rows.as_bytes()).is_ok())
}

/// Promote only the reader whose content matches the verified release receipt.
pub(crate) fn install_from_release(sys: &dyn Sys, expected: &str) -> Result<(), InstallError> {
    let staged = sys.home().join(".local/bin/pg-process-cwds");
    let staged = staged
        .to_str()
        .ok_or_else(|| "process reader staging path is not UTF-8".to_owned())?;
    if digest(sys, staged)? != expected {
        return Err(InstallError::Fatal(
            "process reader staging differs from the release receipt".into(),
        ));
    }
    if current(sys)? && digest(sys, READER)? == expected {
        return Ok(());
    }
    let temp = privileged_stage(
        sys,
        &["sudo", "-n", "mktemp", &format!("{STAGING}XXXXXXXX")],
        "process reader privileged staging failed",
    )?;
    let temp = temp.trim();
    if !temp.strip_prefix(STAGING).is_some_and(|suffix| {
        !suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
    }) || Path::new(temp).parent() != Path::new(READER).parent()
    {
        return Err(InstallError::PrivilegedStaging(
            "process reader privileged staging failed".into(),
        ));
    }
    let publish = || -> Result<(), InstallError> {
        let install = [
            "sudo", "-n", "install", "-o", "root", "-g", "root", "-m", "0755", "--", staged, temp,
        ];
        privileged_stage(sys, &install, "process reader privileged install failed")?;
        if digest(sys, temp)? != expected {
            return Err(InstallError::Fatal(
                "process reader staged artifact changed during copy".into(),
            ));
        }
        privileged_stage(
            sys,
            &["sudo", "-n", "setcap", CAPABILITY, temp],
            "process reader privileged setcap failed",
        )?;
        if !metadata_current(sys, temp)? {
            return Err(InstallError::Fatal(
                "process reader staged owner, mode or capability verification failed".into(),
            ));
        }
        if !probe(sys, temp) {
            return Err(InstallError::Fatal(
                "process reader staged inventory protocol failed".into(),
            ));
        }
        if !sys.run(&["sudo", "-n", "mv", "-fT", temp, READER])?.0 {
            return Err(InstallError::Fatal(
                "process reader privileged mv failed".into(),
            ));
        }
        Ok(())
    };
    if let Err(error) = publish() {
        let _ = sys.run(&["sudo", "-n", "rm", "-f", "--", temp]);
        return Err(error);
    }
    if !current(sys)? || digest(sys, READER)? != expected {
        return Err(InstallError::Fatal("process reader release readback failed identity, capability or inventory protocol verification".into()));
    }
    Ok(())
}

/// Mark only privileged commands that cannot touch the installed reader as deferrable.
fn privileged_stage(sys: &dyn Sys, args: &[&str], failure: &str) -> Result<String, InstallError> {
    match sys.run(args) {
        Ok((true, output)) => Ok(output),
        Ok((false, _)) => Err(InstallError::PrivilegedStaging(failure.into())),
        Err(error) => Err(InstallError::PrivilegedStaging(error)),
    }
}

/// Read a fixed-format digest without accepting arbitrary tool output as a file identity.
fn digest(sys: &dyn Sys, path: &str) -> Result<String, String> {
    let (success, output) = sys.run(&["sha256sum", "--", path])?;
    output
        .split_whitespace()
        .next()
        .filter(|value| success && crate::runner::download::valid_hash(value))
        .map(str::to_owned)
        .ok_or_else(|| "process reader digest unavailable".into())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::{cell::RefCell, path::PathBuf};

    #[derive(Default)]
    pub(crate) struct Host {
        pub(crate) calls: RefCell<Vec<Vec<String>>>,
        pub(crate) installed: RefCell<bool>,
        pub(crate) refused: Option<&'static str>,
        activated_head: Option<&'static str>,
        bad_protocol: bool,
        build_head: Option<&'static str>,
        missing_hygiene_receipt: bool,
        release_schema: u64,
        old_protocol: bool,
        bad_readback: bool,
        reader_staged: bool,
        staged_digest: Option<String>,
        home: Option<PathBuf>,
    }

    impl Host {
        /// Use a release fixture's home and staged digest with the selected sudo refusal.
        pub(crate) fn for_release(
            home: &Path,
            refused: Option<&'static str>,
            digest: Option<String>,
        ) -> Self {
            Self {
                home: Some(home.into()),
                refused,
                staged_digest: digest,
                ..Self::default()
            }
        }

        /// Supply the user release receipt returned by the fixture host.
        fn receipt(&self, head: &str) -> serde_json::Value {
            let mut output = serde_json::json!({
                "schema": 1, "status": "current", "head": head,
                "process_reader_current": !self.reader_staged,
                "binaries": {"pg-process-cwds": "a".repeat(64)},
            });
            if !self.missing_hygiene_receipt {
                output["binaries"]["pg-disk-hygiene"] = "c".repeat(64).into();
            }
            if let Some(build_head) = self.build_head {
                output["build_head"] = build_head.into();
            }
            if let Some(activated_head) = self.activated_head {
                output["activated_head"] = activated_head.into();
            }
            if self.release_schema == 2 {
                output["schema"] = 2.into();
                output["build_head"] = output.as_object_mut().unwrap().remove("head").unwrap();
                for hash in output["binaries"].as_object_mut().unwrap().values_mut() {
                    *hash = serde_json::json!({"sha256": hash});
                }
            }
            output
        }
    }

    impl Sys for Host {
        fn run(&self, args: &[&str]) -> Result<(bool, String), String> {
            self.calls
                .borrow_mut()
                .push(args.iter().map(|x| x.to_string()).collect());
            if matches!(args, ["sudo", "-n", step, ..] if Some(*step) == self.refused) {
                return Ok((false, String::new()));
            }
            match args {
                ["cmp", "-s", _, READER] => Ok((*self.installed.borrow(), String::new())),
                ["git", "-C", "/fixture/repo", "rev-parse", "HEAD"] => {
                    Ok((true, "fixture-head".into()))
                }
                ["git", "-C", "/fixture/repo", "merge-base", "--is-ancestor", _, _] => {
                    Ok((true, String::new()))
                }
                ["stat", "-c", "%u:%g:%a", _] => Ok((true, "0:0:755".into())),
                ["sha256sum", "--", path] => {
                    let digest = if *path == READER && !*self.installed.borrow() {
                        "b".repeat(64)
                    } else {
                        self.staged_digest.clone().unwrap_or_else(|| "a".repeat(64))
                    };
                    Ok((true, format!("{digest}  {path}")))
                }
                ["getcap", path] => Ok((true, format!("{path} {CAPABILITY}"))),
                ["host-sync", "--check-release", "/fixture/repo", head] => {
                    Ok((true, self.receipt(head).to_string()))
                }
                [_, "--hygiene-references"] if self.bad_protocol => Ok((true, "[[],false]".into())),
                [READER, "--hygiene-references"] if self.bad_readback => Ok((false, String::new())),
                [_, "--hygiene-references"] if self.old_protocol => Ok((false, String::new())),
                [_, "--hygiene-references"] => Ok((
                    true,
                    r#"{"version":1,"cwds":[],"open_paths":[],"cargo_targets":[]}"#.into(),
                )),
                ["sudo", "-n", "mktemp", _] => Ok((true, format!("{STAGING}fixture"))),
                ["sudo", "-n", "mv", "-fT", _, READER] => {
                    *self.installed.borrow_mut() = true;
                    Ok((true, String::new()))
                }
                ["sudo", "-n", "install" | "setcap" | "rm", ..] => Ok((true, String::new())),
                _ => panic!("unexpected host step {args:?}"),
            }
        }

        fn home(&self) -> PathBuf {
            self.home
                .clone()
                .unwrap_or_else(|| PathBuf::from("/fixture"))
        }

        /// Declare the fake host's existing root-owned reader.
        fn process_reader_enrolled(&self) -> std::io::Result<bool> {
            Ok(true)
        }
    }

    /// The privileged reader uses the same versioned release records as other binaries.
    #[test]
    fn process_reader_uses_a_schema_two_release_receipt() {
        let host = Host {
            release_schema: 2,
            ..Host::default()
        };
        assert_eq!(
            release_digest(&host.receipt("fixture-head"), "fixture-head"),
            Some("a".repeat(64).as_str())
        );
    }

    /// An activated checkout can reuse artifacts built from the same Rust tree.
    #[test]
    fn process_reader_accepts_activated_release_with_earlier_build_head() {
        let host = Host {
            activated_head: Some("activated-head"),
            build_head: Some("earlier-build"),
            ..Host::default()
        };
        assert_eq!(
            release_digest(&host.receipt("activated-head"), "activated-head"),
            Some("a".repeat(64).as_str())
        );
    }

    /// A pending promotion leaves the user release installed, while current readers must match it.
    #[test]
    fn landed_reader_readback_distinguishes_staged_and_published_releases() {
        for (reader_staged, digest_matches, expected) in [
            (true, false, "installed"),
            (false, false, "stale"),
            (false, true, "installed"),
        ] {
            let host = Host {
                installed: RefCell::new(digest_matches),
                reader_staged,
                ..Host::default()
            };
            let step = super::super::deploy_host::Step {
                sys: &host,
                repo: "/fixture/repo".into(),
                rev: "fixture-head".into(),
            };
            assert_eq!(
                step.read("bin:pg-process-cwds").unwrap().is_active,
                expected
            );
        }
    }

    /// A checkout advance alone does not attest a new deployed release.
    #[test]
    fn process_reader_rejects_a_receipt_activated_at_a_different_head() {
        let host = Host {
            activated_head: Some("earlier-head"),
            ..Host::default()
        };
        assert!(release_digest(&host.receipt("checkout-head"), "checkout-head").is_none());
    }

    /// A changed staged artifact is copied, granted capabilities and atomically promoted.
    #[test]
    fn stale_process_reader_is_upgraded_before_deployment_reports_installed() {
        let host = Host::default();
        let receipt = host.receipt("fixture-head");
        let digest = release_digest(&receipt, "fixture-head").unwrap();
        assert!(!current(&host).unwrap());
        install_from_release(&host, digest).unwrap();
        assert!(published(&host, digest).unwrap());
        assert!(current(&host).unwrap());
        install_from_release(&host, digest).unwrap();
        let calls = host.calls.borrow();
        let stages: Vec<_> = calls
            .iter()
            .filter(|args| args[0] == "sudo")
            .map(|args| args[2].as_str())
            .collect();
        assert_eq!(stages, ["mktemp", "install", "setcap", "mv"]);
        let probe = calls
            .iter()
            .position(|args| args == &[format!("{STAGING}fixture"), "--hygiene-references".into()])
            .unwrap();
        let publish = calls
            .iter()
            .position(|args| args.get(2).is_some_and(|arg| arg == "mv"))
            .unwrap();
        assert!(probe < publish);
    }

    /// A byte match cannot stand in for verification of the installed inventory protocol.
    #[test]
    fn process_reader_with_legacy_inventory_is_not_current() {
        let host = Host {
            installed: RefCell::new(true),
            bad_protocol: true,
            ..Host::default()
        };
        assert!(!current(&host).unwrap());
    }

    /// Promotion fails before replacement when the inventory probe or release identity is wrong.
    #[test]
    fn invalid_inventory_or_unverified_artifact_cannot_replace_the_reader() {
        let host = Host {
            bad_protocol: true,
            missing_hygiene_receipt: true,
            ..Host::default()
        };
        assert!(release_digest(&host.receipt("fixture-head"), "fixture-head").is_none());
        assert!(install_from_release(&host, &"c".repeat(64))
            .unwrap_err()
            .to_string()
            .contains("release receipt"));
        assert!(install_from_release(&host, &"a".repeat(64))
            .unwrap_err()
            .to_string()
            .contains("inventory"));
        assert!(!*host.installed.borrow());
        assert!(!host
            .calls
            .borrow()
            .iter()
            .any(|args| args.get(2).is_some_and(|arg| arg == "mv")));
    }

    /// Metadata and a matching digest alone cannot verify an unusable inventory interface.
    #[test]
    fn release_readback_rejects_process_reader_without_inventory_protocol() {
        let host = Host {
            installed: RefCell::new(true),
            old_protocol: true,
            ..Host::default()
        };
        assert!(artifact_current(&host).unwrap());
        assert!(host
            .calls
            .borrow()
            .iter()
            .flatten()
            .all(|arg| arg != "--hygiene-references"));
        assert!(!current(&host).unwrap());
        assert_eq!(
            install_from_release(&host, &"a".repeat(64))
                .unwrap_err()
                .to_string(),
            "process reader staged inventory protocol failed"
        );
        assert!(host
            .calls
            .borrow()
            .iter()
            .all(|args| args.get(2).is_none_or(|arg| arg != "mv")));
    }

    /// A mismatched staged artifact must fail before issuing a privileged command.
    #[test]
    fn process_reader_promotion_refuses_unreceipted_artifact() {
        let host = Host::default();
        assert_eq!(
            install_from_release(&host, &"b".repeat(64))
                .unwrap_err()
                .to_string(),
            "process reader staging differs from the release receipt"
        );
        assert!(host.calls.borrow().iter().all(|args| args[0] != "sudo"));
    }

    /// The swap command and its readback stay fatal even when failure is reported by sudo.
    #[test]
    fn process_reader_errors_during_or_after_swap_are_fatal() {
        for (refused, bad_readback, step) in [
            (Some("mv"), false, "privileged mv failed"),
            (None, true, "release readback failed"),
        ] {
            let host = Host {
                refused,
                bad_readback,
                ..Host::default()
            };
            let error = install_from_release(&host, &"a".repeat(64)).unwrap_err();
            assert!(matches!(error, InstallError::Fatal(error) if error.contains(step)));
        }
    }
}
