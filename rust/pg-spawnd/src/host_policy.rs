//! Host policy shared with fleet session placement.

use chrono::{DateTime, NaiveDate, Utc};
use serde_json::Value;
use std::{
    env, fs, io,
    path::{Path, PathBuf},
    time::SystemTime,
};

pub(crate) use pg_worker_core::host_policy_copy::FILENAME;

fn configured_path(key: &str) -> Result<Option<PathBuf>, String> {
    match env::var_os(key) {
        Some(path) if path.is_empty() => Err(format!("host policy configuration: {key} is empty")),
        Some(path) => Ok(Some(path.into())),
        None => Ok(None),
    }
}

fn configured_ops() -> Result<Option<PathBuf>, String> {
    if let Some(ops) = configured_path("PLANGRAPH_FLEET_OPS")? {
        return Ok(Some(ops));
    }
    if let Some(router) = configured_path("ROUTER_HOME")? {
        return Ok(Some(router.join("ops")));
    }
    Ok(None)
}

fn executable_ops() -> Option<PathBuf> {
    Some(env::current_exe().ok()?.parent()?.parent()?.join("ops")).filter(|ops| ops.is_dir())
}

/// The copy `host-sync` installs on every host, when it exists. The config root
/// is the one `host-sync` writes under: `XDG_CONFIG_HOME`, else `HOME` or
/// `USERPROFILE` with `.config`.
fn installed_policy() -> Option<PathBuf> {
    let set = |key: &str| env::var_os(key).filter(|value| !value.is_empty());
    let root = set("XDG_CONFIG_HOME").map(PathBuf::from).or_else(|| {
        set("HOME")
            .or_else(|| set("USERPROFILE"))
            .map(|home| PathBuf::from(home).join(".config"))
    })?;
    let path = pg_worker_core::host_policy_copy::under(&root);
    path.is_file().then_some(path)
}

const NO_POLICY: &str = "host policy unavailable: cannot locate fleet ops; run host-sync \
    --install-host-policy or set FLEET_HOST_POLICY or PLANGRAPH_FLEET_OPS";

fn fleet_ops() -> Result<Option<PathBuf>, String> {
    if let Some(ops) = configured_ops()? {
        return Ok(Some(ops));
    }
    Ok(executable_ops())
}

/// Session launch also supports invocation from the router's working directory.
pub fn session_ops_dir() -> Result<PathBuf, String> {
    Ok(fleet_ops()?.unwrap_or_else(|| "ops".into()))
}

pub(crate) fn load(default: Option<&Path>) -> Result<Option<Value>, String> {
    let explicit = configured_path("FLEET_HOST_POLICY")?;
    let path = match (&explicit, default) {
        (Some(path), _) => path.clone(),
        (None, Some(path)) => path.to_owned(),
        (None, None) => match configured_ops()? {
            Some(ops) => ops.join(FILENAME),
            // The per-host copy is what an installed spawner reads when the
            // router's data checkout is not on that host.
            None => installed_policy()
                .or_else(|| executable_ops().map(|ops| ops.join(FILENAME)))
                .ok_or(NO_POLICY)?,
        },
    };
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error)
            if explicit.is_none()
                && error.kind() == io::ErrorKind::NotFound
                && matches!(fs::symlink_metadata(&path), Err(error) if error.kind() == io::ErrorKind::NotFound) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(format!("host policy could not be read: {error}")),
    };
    let policy: Value = serde_json::from_slice(&bytes)
        .map_err(|error| format!("host policy contains invalid JSON: {error}"))?;
    if !policy.is_object()
        || policy.get("hosts").is_some_and(|hosts| {
            hosts.as_array().is_none_or(|rows| {
                rows.iter().any(|row| {
                    row["name"]
                        .as_str()
                        .is_none_or(|name| name.trim().is_empty())
                })
            })
        })
    {
        return Err(
            "host policy must be an object with a list of named hosts when hosts is set".into(),
        );
    }
    Ok(Some(policy))
}

pub(crate) fn hosts(policy: Option<&Value>) -> impl Iterator<Item = &Value> {
    policy
        .and_then(|policy| policy["hosts"].as_array())
        .into_iter()
        .flatten()
        .filter(|row| row["name"].is_string())
}

/// Check a caller-supplied spawn host against routing's dated exceptions.
pub fn named_spawn_refusal(host: &str) -> Option<String> {
    let policy = match load(None) {
        Ok(policy) => policy?,
        Err(error) => return Some(error),
    };
    hosts(Some(&policy)).next()?;
    let today = DateTime::<Utc>::from(SystemTime::now()).date_naive();
    let excepted = policy["host_exceptions"].as_array().is_some_and(|rows| {
        rows.iter().any(|row| {
            row["host"].as_str() == Some(host)
                && row["decision"].as_str().is_some_and(valid_decision)
                && row["until"]
                    .as_str()
                    .and_then(policy_date)
                    .is_some_and(|until| until >= today)
        })
    });
    (!excepted).then(|| {
        let host = pg_worker_core::redact::redact(host);
        format!("refused: placement is on. Omit the spawn host or ask routing to record an unexpired host_exceptions row for {host:?}")
    })
}

pub use pg_worker_core::review_run::valid_decision;

fn policy_date(text: &str) -> Option<NaiveDate> {
    let date = text.parse::<NaiveDate>().ok()?;
    (text.len() == 10 && date.to_string() == text).then_some(date)
}

/// Resolve the local execution host label for writer test and build instructions.
pub(crate) fn test_build_host() -> String {
    std::env::var("PLANGRAPH_HOST_NAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .unwrap_or_else(|_| pg_worker_core::cargo_pool::host_name())
}
