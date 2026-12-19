//! The host side of a train deploy (`land-train deploy-host --op check|install|read|disable --unit U
//! --repo CHECKOUT --rev LANDED`), run on the host that installs. It works from the host's checkout, which
//! must contain the landed revision before anything is installed.
//!
//! A unit is one the deploy manifest names; its family's files are copied into the user unit directory when
//! they differ, the enabled unit is enabled, and the unit is restarted (a oneshot runs once); `install`
//! prints the invocation the restart started. `bin:<name>` is built and published by
//! `host-sync --install-release` and read back with `host-sync --check-release`, so `installed` means the
//! published binary was built from a tree that contains the landed revision. `check` is the install dry
//! run: one `MISSING binary|file|env|path NAME` line per absent thing.
use super::deploy_derive::Crates;
use super::deploy_run::{RunRead, ABSENT};
use crate::deploy_manifest::systemd::Properties;
use crate::deploy_manifest::{Manifest, UnitEntry};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// The commands a host step runs, so tests see them without a host.
pub trait Sys {
    /// Runs `argv`; returns whether it exited 0 and its stdout.
    fn run(&self, argv: &[&str]) -> Result<(bool, String), String>;
    fn home(&self) -> PathBuf;

    /// Check for the existing root-owned reader enrolled by the operator.
    #[cfg(target_os = "linux")]
    fn process_reader_enrolled(&self) -> std::io::Result<bool> {
        use std::io::ErrorKind;
        use std::os::unix::fs::MetadataExt;
        match std::fs::metadata(super::deploy_process_reader::READER) {
            Ok(metadata) => Ok(metadata.is_file() && metadata.uid() == 0),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }
}

pub struct RealSys;

impl Sys for RealSys {
    /// Run host commands, using the bundled host-sync when no standalone command is installed.
    fn run(&self, argv: &[&str]) -> Result<(bool, String), String> {
        let (cmd, args) = argv.split_first().ok_or("empty command")?;
        let mut command = std::process::Command::new(cmd);
        command.args(args);
        #[cfg(target_os = "linux")]
        let output = if args == ["--hygiene-references"] {
            pg_worker_core::host_command::capture(&mut command, std::time::Duration::from_secs(30))
        } else {
            command.output()
        };
        #[cfg(not(target_os = "linux"))]
        let output = command.output();
        let out = output
            .or_else(|error| {
                if *cmd != "host-sync" || error.kind() != std::io::ErrorKind::NotFound {
                    return Err(error);
                }
                // Installing a release can replace this process's executable before readback.
                let bundled = std::env::current_exe()
                    .ok()
                    .filter(|path| crate::host_sync::is_executable(path))
                    .unwrap_or_else(|| {
                        crate::host_sync::release::binary_dir(&self.home())
                            .join(crate::host_sync::release::executable("plangraph"))
                    });
                std::process::Command::new(bundled)
                    .arg("host-sync")
                    .args(args)
                    .output()
            })
            .map_err(|e| format!("{cmd}: {e}"))?;
        Ok((
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
        ))
    }
    fn home(&self) -> PathBuf {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_default()
    }
}

/// One host step.
pub struct Step<'a> {
    pub sys: &'a dyn Sys,
    pub repo: PathBuf,
    pub rev: String,
}

const SHOW: &str = "LoadState,ActiveState,Result,ExecMainExitTimestamp,InvocationID,Type";

/// A [`RunRead`] from `systemctl show -p ...` output; a unit systemd does not know is `absent`.
pub fn parse_show(text: &str) -> RunRead {
    let props = Properties::parse(text);
    let get = |key| props.get(key);
    let absent = get("LoadState") == Some("not-found");
    RunRead {
        is_active: if absent {
            ABSENT.into()
        } else {
            get("ActiveState").unwrap_or("unknown").into()
        },
        result: get("Result").map(str::to_owned),
        exec_main_exit_timestamp: get("ExecMainExitTimestamp").map(str::to_owned),
        oneshot: get("Type") == Some("oneshot"),
        invocation: get("InvocationID").map(str::to_owned),
    }
}

/// Translate binary release verification into the deployment status contract.
fn binary_status(installed: bool) -> RunRead {
    RunRead {
        is_active: if installed { "installed" } else { "stale" }.into(),
        result: None,
        exec_main_exit_timestamp: None,
        oneshot: false,
        invocation: None,
    }
}

/// Validate a release receipt (schema 1 or 2) for `bin` and require a matching head when supplied.
pub(super) fn parse_release_receipt(
    receipt: &serde_json::Value,
    bin: &str,
    expected_head: Option<&str>,
) -> bool {
    release_binary_digest(receipt, bin, expected_head).is_some()
}

/// Read the named artifact digest from either supported receipt representation.
pub(super) fn release_binary_digest<'a>(
    receipt: &'a serde_json::Value,
    bin: &str,
    expected_head: Option<&str>,
) -> Option<&'a str> {
    let schema = receipt.get("schema").and_then(|s| s.as_u64());
    if !schema.is_none_or(|s| s == 1 || s == 2) {
        return None;
    }
    let head_ok = expected_head.is_none_or(|want| {
        receipt
            .get("build_head")
            .or_else(|| receipt.get("head"))
            .and_then(|v| v.as_str())
            == Some(want)
    });
    if !head_ok {
        return None;
    }
    receipt["binaries"]
        .as_object()?
        .iter()
        .filter(|(name, _)| name.trim_end_matches(".exe") == bin)
        .find_map(|(_, value)| {
            let digest = match schema {
                Some(1) => value.as_str(),
                Some(2) => value.get("sha256").and_then(serde_json::Value::as_str),
                _ => value
                    .as_str()
                    .or_else(|| value.get("sha256").and_then(serde_json::Value::as_str)),
            }?;
            (!digest.is_empty()).then_some(digest)
        })
}

impl Step<'_> {
    fn manifest(&self) -> Result<Manifest, String> {
        Manifest::load_from_repo(&self.repo)
    }

    /// The manifest family that installs `unit`.
    fn entry(&self, manifest: &Manifest, unit: &str) -> Result<UnitEntry, String> {
        manifest
            .unit
            .iter()
            .find(|u| {
                u.installed_enable_unit().ok() == Some(unit)
                    || u.installed_service_unit().as_deref() == Some(unit)
            })
            .cloned()
            .ok_or_else(|| {
                format!(
                    "{unit} is no enabled unit or timer service of {}",
                    crate::deploy_manifest::MANIFEST_PATH
                )
            })
    }

    fn git(&self, args: &[&str]) -> Result<(bool, String), String> {
        let repo = self.repo.to_string_lossy();
        let mut argv = vec!["git", "-C", &repo];
        argv.extend(args);
        self.sys.run(&argv)
    }

    /// The checkout head, which must contain the landed revision.
    fn require_landed(&self) -> Result<String, String> {
        let (_, head) = self.git(&["rev-parse", "HEAD"])?;
        let head = head.trim().to_owned();
        match self.git(&["merge-base", "--is-ancestor", &self.rev, &head])? {
            (true, _) => Ok(head),
            _ => Err(format!("the checkout at {head} does not contain the landed revision {}; sync the host first", self.rev)),
        }
    }

    /// `--with-keeper-backup` when `bin` is an optional host binary of its crate.
    fn release_flag(&self, bin: &str) -> Vec<&'static str> {
        let tomls: BTreeMap<String, String> = std::fs::read_dir(self.repo.join("rust"))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|d| {
                let text = std::fs::read_to_string(d.path().join("Cargo.toml")).ok()?;
                Some((d.file_name().to_string_lossy().into_owned(), text))
            })
            .collect();
        let optional = Crates::marks(&tomls, "optional-host-binaries");
        if optional.contains(bin) {
            vec!["--with-keeper-backup"]
        } else {
            vec![]
        }
    }

    /// Check unit dependencies or the inputs for publishing a user release binary.
    pub fn check(&self, unit: &str) -> Result<Vec<String>, String> {
        let manifest = self.manifest()?;
        let home = self.sys.home();
        if let Some(bin) = unit.strip_prefix("bin:") {
            if !manifest
                .binary
                .iter()
                .any(|entry| entry.bin == bin && entry.not_deployed.is_none())
            {
                return Err(format!(
                    "{unit} is not a deployable binary in {}",
                    crate::deploy_manifest::MANIFEST_PATH
                ));
            }
            return Ok(super::deploy_host_check::check_binary(
                &self.repo, &home, bin,
            ));
        }
        let entry = self.entry(&manifest, unit)?;
        Ok(super::deploy_host_check::check_unit(
            &self.repo, &home, &entry,
        ))
    }

    /// Installs `unit` and returns the invocation its restart started.
    pub fn install(&self, unit: &str) -> Result<Option<String>, String> {
        self.require_landed()?;
        let repo = self.repo.to_string_lossy().into_owned();
        if let Some(bin) = unit.strip_prefix("bin:") {
            let mut argv = vec!["host-sync", "--install-release", &repo];
            argv.extend(self.release_flag(bin));
            if !self.sys.run(&argv)?.0 {
                return Err(format!("host-sync --install-release failed for {bin}"));
            }
            return Ok(None);
        }
        let entry = self.entry(&self.manifest()?, unit)?;
        let dir = self.sys.home().join(".config/systemd/user");
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        for file in entry.files.iter().filter(|f| !f.ends_with(".in")) {
            let source = self.repo.join(entry.source_dir()).join(file);
            let text = std::fs::read(&source).map_err(|e| format!("{}: {e}", source.display()))?;
            let target = dir.join(file);
            if std::fs::read(&target).ok().as_deref() != Some(text.as_slice()) {
                std::fs::write(&target, &text).map_err(|e| format!("{}: {e}", target.display()))?;
            }
        }
        let enable = entry.installed_enable_unit()?.to_owned();
        for argv in [
            vec!["systemctl", "--user", "daemon-reload"],
            vec!["systemctl", "--user", "enable", enable.as_str()],
            vec!["systemctl", "--user", "restart", unit],
        ] {
            if !self.sys.run(&argv)?.0 {
                return Err(format!("{} failed", argv.join(" ")));
            }
        }
        self.invocation(unit)
    }

    /// Read the invocation started by a host deployment.
    fn invocation(&self, unit: &str) -> Result<Option<String>, String> {
        let (_, id) = self.sys.run(&[
            "systemctl",
            "--user",
            "show",
            "-p",
            "InvocationID",
            "--value",
            unit,
        ])?;
        Ok(Some(id.trim().to_owned()).filter(|s| !s.is_empty()))
    }

    /// Read unit state or verify release identity and any reported current reader.
    pub fn read(&self, unit: &str) -> Result<RunRead, String> {
        if let Some(bin) = unit.strip_prefix("bin:") {
            let installed = match self.require_landed() {
                Ok(head) => {
                    let repo = self.repo.to_string_lossy().into_owned();
                    let mut argv = vec!["host-sync", "--check-release", &repo, &head];
                    argv.extend(self.release_flag(bin));
                    let (ok, out) = self.sys.run(&argv)?;
                    let receipt: serde_json::Value =
                        serde_json::from_str(out.trim()).unwrap_or_default();
                    #[cfg(target_os = "linux")]
                    if ok && bin == "pg-process-cwds" && receipt["process_reader_current"] != false
                    {
                        use super::deploy_process_reader::{published, release_digest};
                        let installed = match release_digest(&receipt, &head) {
                            Some(digest) => published(self.sys, digest)?,
                            None => false,
                        };
                        return Ok(binary_status(installed));
                    }
                    ok && parse_release_receipt(&receipt, bin, Some(&head))
                }
                Err(_) => false,
            };
            return Ok(binary_status(installed));
        }
        let (_, out) = self
            .sys
            .run(&["systemctl", "--user", "show", unit, "-p", SHOW])?;
        Ok(parse_show(&out))
    }

    pub fn disable(&self, unit: &str) -> Result<(), String> {
        if unit.starts_with("bin:") {
            return Ok(());
        }
        match self
            .sys
            .run(&["systemctl", "--user", "disable", "--now", unit])?
        {
            (true, _) => Ok(()),
            _ => Err(format!("systemctl --user disable --now {unit} failed")),
        }
    }
}

/// `land-train deploy-host`: one host step; `check` prints its `MISSING` lines.
pub(super) fn run_cli(flags: &BTreeMap<String, String>) -> Result<Vec<String>, String> {
    let need = |k: &str| {
        flags
            .get(k)
            .cloned()
            .ok_or_else(|| format!("deploy-host: missing --{k}"))
    };
    let step = Step {
        sys: &RealSys,
        repo: PathBuf::from(need("repo")?),
        rev: need("rev")?,
    };
    let unit = need("unit")?;
    match need("op")?.as_str() {
        "check" => step.check(&unit),
        "install" if unit == crate::keeper_deploy::KEEPER => {
            step.require_landed()?;
            let config = std::env::var_os("PG_KEEPER_DEPLOY_CONFIG")
                .map(PathBuf::from)
                .unwrap_or_else(|| step.sys.home().join(".config/plangraph/keeper-deploy.json"));
            crate::keeper_deploy::run_landed(&config, &step.rev)?;
            Ok(step.invocation(&unit)?.into_iter().collect())
        }
        "install" => Ok(step.install(&unit)?.into_iter().collect()),
        "read" => Ok(vec![
            serde_json::to_string(&step.read(&unit)?).map_err(|e| e.to_string())?
        ]),
        "disable" => step.disable(&unit).map(|()| vec![]),
        op => Err(format!(
            "deploy-host: unknown --op {op} (check, install, read, disable)"
        )),
    }
}
