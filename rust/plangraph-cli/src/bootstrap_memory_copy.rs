//! Installs the Omnigraph copy timer through the existing host deployment path.

use plangraph_cli::land::deploy_host::{RealSys, Step, Sys};
use std::path::Path;

const TIMER: &str = "og-memory-copy.timer";

/// Parse bootstrap's checkout and dry-run mode and report the installation result.
pub fn run(args: &[String]) -> i32 {
    let [repo, flag, dry] = args else {
        eprintln!("usage: plangraph bootstrap-memory-copy CHECKOUT --dry-run 0|1");
        return 2;
    };
    if flag != "--dry-run" || !matches!(dry.as_str(), "0" | "1") {
        eprintln!("usage: plangraph bootstrap-memory-copy CHECKOUT --dry-run 0|1");
        return 2;
    }
    match install(&RealSys, Path::new(repo), dry == "1") {
        Ok(status) => {
            println!("Omnigraph copy: {status} {TIMER}");
            0
        }
        Err(error) => {
            eprintln!("Omnigraph copy: timer installation failed: {error}");
            1
        }
    }
}

/// Install the manifest family only on a configured Linux host. Dry run never invokes host tools.
fn install(sys: &dyn Sys, repo: &Path, dry_run: bool) -> Result<&'static str, String> {
    if !cfg!(target_os = "linux") {
        return Ok("unsupported platform for");
    }
    if dry_run {
        return Ok("would install");
    }
    if !sys.home().join(".config/plangraph/og-memory.env").is_file() {
        return Ok("Omnigraph configuration missing for");
    }
    Step {
        sys,
        repo: repo.to_owned(),
        rev: "HEAD".into(),
    }
    .install(TIMER)?;
    Ok("installed")
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::{cell::RefCell, fs, path::PathBuf};

    struct Host {
        home: tempfile::TempDir,
        calls: RefCell<Vec<Vec<String>>>,
    }

    impl Sys for Host {
        fn run(&self, argv: &[&str]) -> Result<(bool, String), String> {
            self.calls
                .borrow_mut()
                .push(argv.iter().map(|arg| (*arg).to_owned()).collect());
            Ok((true, "fixture-invocation".into()))
        }

        fn home(&self) -> PathBuf {
            self.home.path().to_owned()
        }
    }

    #[test]
    fn configured_apply_uses_the_manifest_and_starts_the_timer() {
        let host = Host {
            home: tempfile::tempdir().unwrap(),
            calls: RefCell::default(),
        };
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        assert_eq!(
            install(&host, &repo, false).unwrap(),
            "Omnigraph configuration missing for"
        );
        assert!(host.calls.borrow().is_empty());

        let cfg = host.home().join(".config/plangraph");
        fs::create_dir_all(&cfg).unwrap();
        fs::write(cfg.join("og-memory.env"), b"").unwrap();
        assert_eq!(install(&host, &repo, true).unwrap(), "would install");
        assert!(host.calls.borrow().is_empty());
        let units = host.home().join(".config/systemd/user");
        assert!(!units.exists());

        assert_eq!(install(&host, &repo, false).unwrap(), "installed");
        for unit in ["og-memory-copy.service", TIMER] {
            assert_eq!(
                fs::read(units.join(unit)).unwrap(),
                fs::read(repo.join("deploy/systemd").join(unit)).unwrap()
            );
        }
        let calls = host.calls.borrow();
        assert!(calls
            .iter()
            .any(|args| args == &["systemctl", "--user", "enable", TIMER]));
        assert!(calls
            .iter()
            .any(|args| args == &["systemctl", "--user", "restart", TIMER]));
    }
}
