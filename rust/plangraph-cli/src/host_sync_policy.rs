//! Install the fleet launch policy beside the host registry.
//!
//! `pg-spawnd` reads this per-host copy when the router data checkout (and its
//! `router/ops` directory) is not on the host.
use super::Env;
use pg_worker_core::host_policy_copy::{self, FILENAME};
use std::{
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
};

pub(super) fn source(data_dir: &Path) -> PathBuf {
    data_dir.join("router").join("ops").join(FILENAME)
}

pub(super) fn destination(env: &Env) -> Option<PathBuf> {
    let root = env
        .xdg_config_home
        .clone()
        .or_else(|| env.home.as_ref().map(|home| home.join(".config")))?;
    Some(host_policy_copy::under(&root))
}

pub(super) fn install(source: &Path, env: &Env) -> io::Result<String> {
    let destination = destination(env).ok_or_else(|| {
        io::Error::other("HOME is not set; cannot choose the plangraph config directory")
    })?;
    if !source.is_file() {
        return Err(io::Error::other(format!(
            "{} is not a file; copy the fleet launch policy to this host or set FLEET_HOST_POLICY",
            source.display()
        )));
    }
    let bytes = fs::read(source)?;
    if destination.is_file() && fs::read(&destination)? == bytes {
        return Ok(format!("SAME {}", destination.display()));
    }
    pg_worker_core::run::record_io::atomic_write_private(&destination, &bytes)?;
    Ok(format!("INSTALLED {}", destination.display()))
}

pub(super) fn run(args: &[OsString]) -> i32 {
    let [source] = args else {
        eprintln!("usage: host-sync --install-host-policy SOURCE");
        return 2;
    };
    let source = PathBuf::from(source);
    let result = install(&source, &Env::from_process());
    match result {
        Ok(line) => {
            println!("{line}");
            0
        }
        Err(error) => {
            eprintln!("FAIL host policy: {error}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(home: &Path) -> Env {
        Env {
            path: None,
            home: Some(home.to_path_buf()),
            xdg_config_home: None,
            pg_data_dir: None,
            host_name: None,
        }
    }

    #[test]
    fn installs_the_policy_copy_and_is_idempotent() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        let source = source(&data);
        fs::create_dir_all(source.parent().unwrap()).unwrap();
        fs::write(&source, br#"{"hosts":[]}"#).unwrap();
        let home = root.path().join("home");
        let first = install(&source, &env(&home)).unwrap();
        let destination = destination(&env(&home)).unwrap();
        assert!(first.starts_with("INSTALLED "), "{first}");
        assert_eq!(fs::read(&destination).unwrap(), br#"{"hosts":[]}"#);
        assert_eq!(
            install(&source, &env(&home)).unwrap(),
            format!("SAME {}", destination.display())
        );
        fs::write(&source, br#"{"hosts":[{"name":"fixture"}]}"#).unwrap();
        assert!(install(&source, &env(&home))
            .unwrap()
            .starts_with("INSTALLED "));
        assert_eq!(
            fs::read(&destination).unwrap(),
            br#"{"hosts":[{"name":"fixture"}]}"#
        );
    }

    #[test]
    fn a_missing_source_names_the_copy_step() {
        let root = tempfile::tempdir().unwrap();
        let error = install(&root.path().join("missing.json"), &env(root.path())).unwrap_err();
        assert!(error.to_string().contains("not a file"), "{error}");
    }
}
