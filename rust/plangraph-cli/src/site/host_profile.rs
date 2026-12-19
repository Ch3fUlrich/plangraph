//! `plangraph host-profile check|env|drift PROFILE`: the host profile of
//! `configuration/hosts/<host>.toml` checked, written as a unit environment file, or compared with
//! the drives it names. `PROFILE` is a file path or a registry host id read from the product
//! checkout's `configuration/hosts/`.
use super::config::{expand, SiteConfig};
use pg_worker_core::host_profile::{Drive, HostProfile};
use std::path::{Path, PathBuf};

const USAGE: &str = "usage: plangraph host-profile (check|env|drift) PROFILE_FILE_OR_HOST";

/// The profile of `host` in the product checkout, when it has one.
pub fn load_for_host(
    home: &Path,
    cfg: &SiteConfig,
    host: &str,
) -> Result<Option<HostProfile>, String> {
    let path = HostProfile::path_in(&expand(home, &cfg.paths.checkout), host);
    if !path.is_file() {
        return Ok(None);
    }
    HostProfile::load(&path).map(Some)
}

/// Sample configured drives using the same mount checks as host readiness.
pub(crate) fn free_gb(home: &Path) -> impl Fn(&Drive) -> Option<u64> + '_ {
    move |drive| drive.local_free_gb(home)
}

/// Print, validate, or compare a host's profile using the local drive probe.
pub fn run(home: &Path, cfg: &SiteConfig, args: &[String]) -> Result<i32, String> {
    let [action, target, rest @ ..] = args else {
        return Err(USAGE.into());
    };
    let path = if Path::new(target).is_file() {
        PathBuf::from(target)
    } else {
        HostProfile::path_in(&expand(home, &cfg.paths.checkout), target)
    };
    let profile = HostProfile::load(&path)?;
    let free = free_gb(home);
    match (action.as_str(), rest) {
        ("check", []) => {
            println!("OK host={} drives={}", profile.host, profile.drives.len());
            Ok(0)
        }
        ("env", []) => {
            print!("{}", profile.env_file(&home.to_string_lossy(), 0, &free));
            Ok(0)
        }
        ("drift", []) => {
            let found = profile.drift(&free);
            for drift in &found {
                println!("DRIFT {drift}");
            }
            let rollout = crate::host_sync::host_profile::drift(home, &profile)
                .unwrap_or_else(|error| vec![format!("worker environment readback: {error}")]);
            for drift in &rollout {
                println!("DRIFT {drift}");
            }
            let drift = !found.is_empty() || !rollout.is_empty();
            if !drift {
                println!("OK host={} no drift", profile.host);
            }
            Ok(i32::from(drift))
        }
        _ => Err(USAGE.into()),
    }
}
