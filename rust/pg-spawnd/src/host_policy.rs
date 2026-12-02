//! Host policy shared with fleet session placement.

use chrono::{DateTime, NaiveDate, Utc};
use serde_json::Value;
use std::{
    env, fs,
    path::{Path, PathBuf},
    time::SystemTime,
};

pub(crate) const FILENAME: &str = "fleet-launch-policy.json";

/// Resolve fleet operations from the same location used by session launch.
pub fn ops_dir() -> PathBuf {
    env::var_os("PLANGRAPH_FLEET_OPS")
        .map(PathBuf::from)
        .or_else(|| env::var_os("ROUTER_HOME").map(|router| PathBuf::from(router).join("ops")))
        .unwrap_or_else(|| {
            env::current_exe()
                .ok()
                .and_then(|exe| Some(exe.parent()?.parent()?.join("ops")))
                .filter(|ops| ops.is_dir())
                .unwrap_or_else(|| "ops".into())
        })
}

pub(crate) fn load(default: &Path) -> Option<Value> {
    let path = env::var_os("FLEET_HOST_POLICY").map(PathBuf::from);
    serde_json::from_slice(&fs::read(path.as_deref().unwrap_or(default)).ok()?).ok()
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
    let policy = load(&ops_dir().join(FILENAME))?;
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

fn valid_decision(id: &str) -> bool {
    id.strip_prefix("D-").is_some_and(|number| {
        !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
    })
}

fn policy_date(text: &str) -> Option<NaiveDate> {
    let date = text.parse::<NaiveDate>().ok()?;
    (text.len() == 10 && date.to_string() == text).then_some(date)
}
