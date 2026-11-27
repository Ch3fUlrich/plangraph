//! Cargo target environment of a launched session: the host's shared target, never a checkout's.
use std::{
    ffi::{OsStr, OsString},
    path::Path,
};

#[cfg(target_os = "linux")]
use pg_worker_core::{cargo_build_target::Placement, cargo_cache};

type CargoEnv = Vec<(&'static str, OsString)>;

#[cfg(target_os = "linux")]
pub(super) fn lease(
    pin: Option<&Placement>,
) -> std::io::Result<Option<(Option<cargo_cache::BuildMount>, cargo_cache::CacheLease)>> {
    pin.map(|pin| cargo_cache::build_writer_lease(pin, &pin.primary))
        .transpose()
}

#[cfg(target_os = "linux")]
pub(super) fn launch_env(home: &Path, cwd: &Path) -> Result<(CargoEnv, Option<Placement>), String> {
    use pg_worker_core::cargo_build_target::{self, BUILD_MOUNTS, PIN_ENV};
    let vars = if std::env::var_os(PIN_ENV).is_some()
        || std::env::var_os(BUILD_MOUNTS).is_some_and(|value| !value.is_empty())
    {
        let pin = cargo_build_target::resolve_child().map_err(|error| error.to_string())?;
        let encoded = serde_json::to_string(&pin).map_err(|error| error.to_string())?;
        let target = pin.primary.clone().into_os_string();
        return Ok((
            vec![
                ("CARGO_TARGET_DIR", target.clone()),
                ("CARGO_BUILD_BUILD_DIR", target.clone()),
                ("PLANGRAPH_CARGO_TARGET_DIR", target),
                (PIN_ENV, encoded.into()),
            ],
            Some(pin),
        ));
    } else {
        target_env(
            std::env::var_os("CARGO_TARGET_DIR").as_deref(),
            std::env::var_os("PLANGRAPH_CARGO_TARGET_DIR").as_deref(),
            home,
            cwd,
        )?
    };
    Ok((vars, None))
}

/// `CARGO_TARGET_DIR` (and `PLANGRAPH_CARGO_TARGET_DIR`, for children that resolve it themselves)
/// of a session started here. `PLANGRAPH_CARGO_TARGET_DIR` in the host environment names the
/// host's target, for example on its data drive; without it the default shared target applies. A
/// `CARGO_TARGET_DIR` already set by the caller is kept.
pub(super) fn target_env(
    inherited: Option<&OsStr>,
    configured: Option<&OsStr>,
    home: &Path,
    cwd: &Path,
) -> Result<Vec<(&'static str, OsString)>, String> {
    if inherited.is_some_and(|value| !value.is_empty()) {
        return Ok(vec![]);
    }
    let target = pg_worker_core::cargo_cache::shared_target_from(configured, home, cwd)
        .map_err(|error| format!("shared cargo target: {error}"))?;
    Ok(vec![
        ("CARGO_TARGET_DIR", target.clone().into_os_string()),
        ("PLANGRAPH_CARGO_TARGET_DIR", target.into_os_string()),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairs(env: Vec<(&'static str, OsString)>) -> Vec<(&'static str, String)> {
        env.into_iter()
            .map(|(k, v)| (k, v.to_string_lossy().into_owned()))
            .collect()
    }

    #[test]
    fn a_configured_data_drive_target_is_what_the_session_builds_into() {
        let home = Path::new("/srv/fixture-home");
        let cwd = Path::new("/work/tree");
        let env = target_env(None, Some(OsStr::new("/mnt/data/cargo-target")), home, cwd).unwrap();
        assert_eq!(
            pairs(env),
            [
                ("CARGO_TARGET_DIR", "/mnt/data/cargo-target".into()),
                (
                    "PLANGRAPH_CARGO_TARGET_DIR",
                    "/mnt/data/cargo-target".into()
                )
            ]
        );
        let home_relative =
            target_env(None, Some(OsStr::new("~/cache/target")), home, cwd).unwrap();
        assert_eq!(pairs(home_relative)[0].1, "/srv/fixture-home/cache/target");
    }

    #[test]
    fn the_default_is_the_shared_target_and_a_caller_setting_wins() {
        let home = Path::new("/srv/fixture-home");
        let cwd = Path::new("/work/tree");
        let env = target_env(None, None, home, cwd).unwrap();
        assert_eq!(
            pairs(env)[0].1,
            "/srv/fixture-home/.cache/plangraph/cargo-target"
        );
        let kept = target_env(
            Some(OsStr::new("/already/set")),
            Some(OsStr::new("/mnt/data/cargo-target")),
            home,
            cwd,
        )
        .unwrap();
        assert!(kept.is_empty());
        assert_eq!(
            target_env(Some(OsStr::new("")), None, home, cwd)
                .unwrap()
                .len(),
            2
        );
    }

    #[test]
    fn an_unresolvable_user_home_is_an_error_not_a_target() {
        let home = Path::new("/srv/fixture-home");
        let cwd = Path::new("/work/tree");
        let error = target_env(None, Some(OsStr::new("~nouser-fixture-zz/x")), home, cwd)
            .expect_err("a ~user that does not exist must not resolve");
        assert!(error.starts_with("shared cargo target:"), "{error}");
        // A caller's CARGO_TARGET_DIR is kept before the setting is read at all.
        assert!(target_env(
            Some(OsStr::new("/already/set")),
            Some(OsStr::new("~nouser-fixture-zz/x")),
            home,
            cwd
        )
        .unwrap()
        .is_empty());
    }
}
