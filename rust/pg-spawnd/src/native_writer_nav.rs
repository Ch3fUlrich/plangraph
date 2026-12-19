//! The worktree's default navigation index is built for the admitted base and named in
//! the run record before the writer turn starts.
use serde_json::{json, Value};
use std::io::ErrorKind;
use std::process::{Command, Output, Stdio};

/// Prefix of the run reason when the index for the admitted commit could not be built.
pub(crate) const CONTEXT_REFUSED: &str = "context_refused";

/// Build the default index from a prepared `nav-build --commit` command, retrying
/// the pinned form and recording a warning for an older pg-ctx.
pub(crate) fn build_default_index(
    command: impl Fn() -> Command,
    commit: &str,
) -> Result<Option<Value>, String> {
    let mut preferred = command();
    preferred.arg("--default");
    let Some(output) = run_build(preferred)? else {
        return Ok(None);
    };
    if !output.status.success() && legacy_usage(&output.stderr) {
        let mut index = build_index(command(), commit)?;
        if let Some(index) = &mut index {
            index["warning"] = json!(
                "pg-ctx does not support --default. Use pg-ctx nav with --commit and --index."
            );
        }
        return Ok(index);
    }
    parse_report(output, commit).map(Some)
}

/// Recognize the old CLI's usage text. Other failures still refuse writer admission.
fn legacy_usage(stderr: &[u8]) -> bool {
    String::from_utf8_lossy(stderr).lines().any(|line| {
        let line = line.trim();
        let usage = line.strip_prefix("pg-ctx: ").unwrap_or(line);
        usage.starts_with("usage: pg-ctx ")
            && usage.contains("nav-build")
            && !usage.contains("--default")
    })
}

/// Run the legacy pinned form, returning None when pg-ctx is missing.
fn build_index(command: Command, commit: &str) -> Result<Option<Value>, String> {
    run_build(command)?
        .map(|output| parse_report(output, commit))
        .transpose()
}

/// Capture the builder's exit and both streams without reading the writer's stdin.
fn run_build(mut command: Command) -> Result<Option<Output>, String> {
    pg_worker_core::host_command::child_stdin(&mut command, None)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = match pg_worker_core::stall::spawn_retrying(&mut command) {
        Ok(child) => child,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("pg-ctx: {error}")),
    };
    child
        .wait_with_output()
        .map(Some)
        .map_err(|error| format!("pg-ctx: {error}"))
}

/// Bind the build report to the admitted commit in either CLI version.
fn parse_report(output: Output, commit: &str) -> Result<Value, String> {
    if !output.status.success() {
        return Err(format!(
            "pg-ctx nav-build failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let report: Value = serde_json::from_slice(&output.stdout)
        .map_err(|error| format!("pg-ctx nav-build printed no report: {error}"))?;
    let identity = report["index_identity"].as_str().unwrap_or_default();
    if identity.is_empty() || report["index_commit"] != commit {
        return Err(format!(
            "pg-ctx nav-build reported index {identity:?} for {}, not {commit}",
            report["index_commit"]
        ));
    }
    Ok(json!({
        "index_identity": identity,
        "index_commit": commit,
        "index": report["index"],
    }))
}

/// Build the index for the record's `base_sha` and save it in the record before a writer
/// turn. A failed build refuses the turn with exit `code`; without `pg-ctx` the record says so.
pub(crate) fn admit(
    driver: &mut impl super::Driver,
    record: &mut Value,
    code: i32,
) -> Result<(), (i32, String)> {
    let commit = record["base_sha"].as_str().unwrap_or_default().to_owned();
    record["nav_index"] = match driver.prepare_context(&commit) {
        Ok(Some(index)) => index,
        Ok(None) => json!({"unavailable": "pg-ctx is not installed on this host"}),
        Err(error) => {
            record["nav_index"] = json!({"refused": error, "index_commit": commit});
            let _ = driver.save(record);
            return Err((code, format!("{CONTEXT_REFUSED}: {error}")));
        }
    };
    driver.save(record).map_err(|e| (6, e))
}

#[cfg(test)]
#[path = "native_writer_nav_tests.rs"]
mod tests;
