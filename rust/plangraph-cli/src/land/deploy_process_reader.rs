//! Privileged process reader publication for the landed host deployment.
use super::deploy_host::Sys;
use std::path::Path;

pub(super) const READER: &str = "/usr/local/libexec/pg-process-cwds";
const STAGING: &str = "/usr/local/libexec/.pg-process-cwds.";

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, path::PathBuf};

    #[derive(Default)]
    struct Host {
        calls: RefCell<Vec<Vec<String>>>,
        installed: RefCell<bool>,
    }

    impl Sys for Host {
        fn run(&self, args: &[&str]) -> Result<(bool, String), String> {
            self.calls
                .borrow_mut()
                .push(args.iter().map(|x| x.to_string()).collect());
            match args {
                ["cmp", "-s", _, READER] => Ok((*self.installed.borrow(), String::new())),
                ["stat", "-c", "%u:%g:%a", READER] => Ok((true, "0:0:755".into())),
                ["sha256sum", "--", path] => Ok((true, format!("{}  {path}", "a".repeat(64)))),
                ["getcap", READER] => Ok((true, format!("{READER} cap_sys_ptrace=ep"))),
                ["sudo", "-n", "mktemp", _] => Ok((true, format!("{STAGING}fixture"))),
                ["sudo", "-n", "mv", "-fT", _, READER] => {
                    *self.installed.borrow_mut() = true;
                    Ok((true, String::new()))
                }
                ["sudo", "-n", "install", ..] | ["sudo", "-n", "setcap", ..] => {
                    Ok((true, String::new()))
                }
                _ => panic!("unexpected host step {args:?}"),
            }
        }

        fn home(&self) -> PathBuf {
            PathBuf::from("/fixture")
        }
    }

    /// A changed staged artifact is copied, granted capabilities and atomically promoted.
    #[test]
    fn stale_process_reader_is_upgraded_before_deployment_reports_installed() {
        let host = Host::default();
        assert!(!current(&host).unwrap());
        install(&host).unwrap();
        assert!(current(&host).unwrap());
        install(&host).unwrap();
        let calls = host.calls.borrow();
        let stages: Vec<_> = calls
            .iter()
            .filter(|args| args[0] == "sudo")
            .map(|args| args[2].as_str())
            .collect();
        assert_eq!(stages, ["mktemp", "install", "setcap", "mv"]);
    }
}

/// Require the landed release artifact, root ownership, executable mode and the required capability.
pub(super) fn current(sys: &dyn Sys) -> Result<bool, String> {
    let staged = sys.home().join(".local/bin/pg-process-cwds");
    let staged = staged
        .to_str()
        .ok_or("process reader staging path is not UTF-8")?;
    let identical = sys.run(&["cmp", "-s", staged, READER])?.0;
    if !identical {
        return Ok(false);
    }
    let (status, mode) = sys.run(&["stat", "-c", "%u:%g:%a", READER])?;
    let (capable, capabilities) = sys.run(&["getcap", READER])?;
    Ok(status
        && mode.trim() == "0:0:755"
        && capable
        && capabilities.split_whitespace().last() == Some("cap_sys_ptrace=ep"))
}

/// Publish the exact staged artifact using the host's authorized noninteractive privileged step.
pub(super) fn install(sys: &dyn Sys) -> Result<(), String> {
    if current(sys)? {
        return Ok(());
    }
    let staged = sys.home().join(".local/bin/pg-process-cwds");
    let staged = staged
        .to_str()
        .ok_or("process reader staging path is not UTF-8")?;
    let expected = digest(sys, staged)?;
    let (created, temp) = sys.run(&["sudo", "-n", "mktemp", &format!("{STAGING}XXXXXXXX")])?;
    let temp = temp.trim();
    if !created
        || !temp.strip_prefix(STAGING).is_some_and(|suffix| {
            !suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
        })
        || Path::new(temp).parent() != Path::new(READER).parent()
    {
        return Err("process reader privileged staging failed".into());
    }
    let publish = || {
        let install = [
            "sudo", "-n", "install", "-o", "root", "-g", "root", "-m", "0755", "--", staged, temp,
        ];
        if !sys.run(&install)?.0 {
            return Err("process reader privileged install failed".into());
        }
        if digest(sys, temp)? != expected {
            return Err("process reader staged artifact changed during copy".into());
        }
        for args in [
            &["sudo", "-n", "setcap", "cap_sys_ptrace=ep", temp][..],
            &["sudo", "-n", "mv", "-fT", temp, READER],
        ] {
            if !sys.run(args)?.0 {
                return Err(format!("process reader privileged {} failed", args[2]));
            }
        }
        Ok(())
    };
    if let Err(error) = publish() {
        let _ = sys.run(&["sudo", "-n", "rm", "-f", "--", temp]);
        return Err(error);
    }
    if !current(sys)? {
        return Err("process reader release readback does not match the staged binary".into());
    }
    Ok(())
}

/// Read a fixed-format digest without accepting arbitrary tool output as a file identity.
fn digest(sys: &dyn Sys, path: &str) -> Result<String, String> {
    let (success, output) = sys.run(&["sha256sum", "--", path])?;
    output
        .split_whitespace()
        .next()
        .filter(|value| {
            success && value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
        .map(str::to_owned)
        .ok_or_else(|| "process reader digest unavailable".into())
}
