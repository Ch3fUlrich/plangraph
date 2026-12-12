//! Prepare the role environments. The measure-only hook is not registered here: the launcher
//! writes it into each role's own settings file (a profile shared with other roles would leak it).
use pg_worker_core::{shadow_follow, shadow_seed::ShadowSeed};
use std::{io, path::Path};

const ROLES: [&str; 2] = ["plan-order", "routing"];

/// Build `ROLE.json` from the operator's seed (`ROLE.seed.json`: principal, inbox, data_repo,
/// decision_base, github_repo, github_since and the optional lists) and the role's launch record
/// (live session id and working directory). An existing file is never replaced: the launcher
/// keeps its session and transcript current.
fn generate_config(home: &Path, config: &Path, role: &str) -> io::Result<()> {
    let target = shadow_follow::config_path(home, role);
    if super::exists(&target)? {
        println!("SAME {}", target.display());
        return Ok(());
    }
    let override_dir = std::env::var("ROUTING_STATE_DIR").ok();
    let state = shadow_follow::state_dir(home, override_dir.as_deref());
    let seed = match ShadowSeed::load(config, role) {
        Ok(seed) => Some(seed),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    let session = shadow_follow::launch_session(&state, role);
    let (Some(seed), Some((session, cwd))) = (seed, session) else {
        println!(
            "NEEDS {} and a launch record in {} for {}",
            ShadowSeed::path(config, role).display(),
            state.display(),
            target.display()
        );
        return Ok(());
    };
    super::create(&target, &seed.render(home, &session, &cwd)?)
}

pub(super) fn install(home: &Path, config: &Path) -> io::Result<()> {
    let hook = home.join(".local/bin/turn-budget-hook");
    if !super::super::is_executable(&hook) {
        return Err(io::Error::other(format!(
            "missing executable {}",
            hook.display()
        )));
    }
    pg_worker_core::run::record_io::ensure_private_dir(config)?;
    let _lock = pg_worker_core::lockfile::try_lock(&config.join("install.lock"))
        .map_err(io::Error::other)?
        .ok_or_else(|| io::Error::other("another shadow install is running"))?;
    for role in ROLES {
        let token = super::assignment("PG_TOKEN_FILE", &config.join(format!("{role}.token")))?;
        let source = super::assignment(
            "PLANGRAPH_STATE_CONFIG",
            &config.join(format!("{role}.json")),
        )?;
        super::create(
            &config.join(format!("{role}.env")),
            format!("{token}{source}").as_bytes(),
        )?;
        generate_config(home, config, role)?;
    }
    Ok(())
}
