//! Shared entry point for submitting a pinned review to the split executor.
use super::{measure_review_patches, plan_review_parts, ReviewLimits};
use serde_json::{json, Value};
use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

/// Load review part policy next to the other reviewer reliability settings.
pub fn configured_review_parts() -> Value {
    let root = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os(if cfg!(windows) { "APPDATA" } else { "HOME" })
                .map(|root| std::path::PathBuf::from(root).join(".config"))
        });
    root.and_then(|root| std::fs::read(root.join("plangraph/reliability.json")).ok())
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|doc| doc.get("review_parts").cloned())
        .unwrap_or(Value::Null)
}

/// Detect when the common tool-review policy requires the split executor.
pub fn needs_review_parts(repo: &Path, base: &str, head: &str) -> Result<bool, String> {
    let files = measure_review_patches(repo, base, head, None)?;
    let policy = configured_review_parts();
    let mut limits = ReviewLimits::from_policy(&policy, &Value::Null);
    if let Some(overrides) = policy["legs"].as_object() {
        for id in overrides.keys() {
            let next = ReviewLimits::from_policy(&policy, &json!({"id":id}));
            limits.max_changed_lines = limits.max_changed_lines.min(next.max_changed_lines);
            limits.max_files = limits.max_files.min(next.max_files);
        }
    }
    let plan = plan_review_parts(base, head, &files, limits, &Value::Null, "", false, false)?;
    Ok(plan.manifest.parts.len() > 1)
}

/// Send one pinned split request to the spawner, including the worker checkout.
pub fn dispatch_review_parts(
    checkout: &Path,
    mut card: Value,
    prompt: &str,
    writers: &[String],
    wait_seconds: u64,
    dry: bool,
) -> Result<Value, String> {
    card["review_parts"] = json!(true);
    card["review_checkout"] = json!(checkout);
    let args = json!({
        "role":"review", "verbose":true, "card":card, "prompt":prompt,
        "writer_families":writers, "wait_seconds":wait_seconds, "dry_run":dry
    });
    let mut child = Command::new("pg-spawnd")
        .arg("review-parts")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("could not reach split review supervisor: {error}"))?;
    let mut stdin = child.stdin.take().expect("piped stdin");
    let sent = write!(stdin, "{args}");
    drop(stdin);
    let result = child
        .wait_with_output()
        .map_err(|error| error.to_string())?;
    sent.map_err(|error| error.to_string())?;
    if !result.status.success() {
        return Err(format!(
            "split review supervisor: {}",
            String::from_utf8_lossy(&result.stderr).trim()
        ));
    }
    serde_json::from_slice(&result.stdout)
        .map_err(|error| format!("invalid split review receipt: {error}"))
}
