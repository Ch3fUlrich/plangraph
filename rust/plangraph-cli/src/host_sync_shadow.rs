//! Prepare the role environments. The measure-only hook is not registered here: the launcher
//! writes it into each role's own settings file (a profile shared with other roles would leak it).
use serde_json::{json, Value};
use std::{fs, io, path::Path};

const ROLES: [&str; 2] = ["plan-order", "routing"];

/// Build `ROLE.json` from the operator's seed (`ROLE.seed.json`: principal, inbox, data_repo,
/// decision_base, github_repo, github_since and the optional lists) and the role's launch record
/// (live session id and working directory). An existing file is never replaced: the launcher
/// keeps its session and transcript current.
fn generate_config(home: &Path, config: &Path, role: &str) -> io::Result<()> {
    let target = pg_worker_core::shadow_follow::config_path(home, role);
    if super::exists(&target)? {
        println!("SAME {}", target.display());
        return Ok(());
    }
    let seed = config.join(format!("{role}.seed.json"));
    let override_dir = std::env::var("ROUTING_STATE_DIR").ok();
    let state = pg_worker_core::shadow_follow::state_dir(home, override_dir.as_deref());
    let seed_bytes = match fs::read(&seed) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    let session = pg_worker_core::shadow_follow::launch_session(&state, role);
    let (Some(seed_bytes), Some((session, cwd))) = (seed_bytes, session) else {
        println!(
            "NEEDS {} and a launch record in {} for {}",
            seed.display(),
            state.display(),
            target.display()
        );
        return Ok(());
    };
    let mut document: Value = serde_json::from_slice(&seed_bytes).map_err(io::Error::other)?;
    let object = document
        .as_object_mut()
        .ok_or_else(|| io::Error::other("expected a shadow seed object"))?;
    object.insert("role".into(), json!(role));
    for (key, value) in [
        (
            "directory",
            json!(home.join(".local/state/plangraph/state-shadow")),
        ),
        ("quota", json!(config.join("quota.json"))),
    ] {
        object.entry(key).or_insert(value);
    }
    object.insert("session_id".into(), json!(session));
    object.insert(
        "transcript".into(),
        json!(pg_worker_core::shadow_follow::transcript_for(
            home, &session, &cwd
        )),
    );
    let mut bytes = serde_json::to_vec_pretty(&document).map_err(io::Error::other)?;
    bytes.push(b'\n');
    super::create(&target, &bytes)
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
