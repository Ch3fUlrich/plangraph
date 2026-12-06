//! The navigation index a writer turn gets: built by `pg-ctx nav-build --commit` for the
//! admitted base and named in the run record before the turn starts.
use serde_json::{json, Value};
use std::io::ErrorKind;
use std::process::{Command, Stdio};

/// Prefix of the run reason when the index for the admitted commit could not be built.
pub(crate) const CONTEXT_REFUSED: &str = "context_refused";

/// Run `command` (a `pg-ctx nav-build --commit <commit>` invocation) and return the record
/// entry naming the index and its commit. `None` when the host has no `pg-ctx` installed.
pub(crate) fn build_index(mut command: Command, commit: &str) -> Result<Option<Value>, String> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = match pg_worker_core::stall::spawn_retrying(&mut command) {
        Ok(child) => child,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("pg-ctx: {error}")),
    };
    let output = child
        .wait_with_output()
        .map_err(|error| format!("pg-ctx: {error}"))?;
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
    Ok(Some(json!({
        "index_identity": identity,
        "index_commit": commit,
        "index": report["index"],
    })))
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
