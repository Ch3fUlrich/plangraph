//! CLI adapter to the existing admission gate, pending its Rust port.
use serde_json::Value;
use std::path::Path;
use std::process::Stdio;

// Invoke the canonical helper once so review ancestry uses the same observed
// origin tip as the freshness decision.
const CHECK: &str = "import json, sys; from plangraph.spawner.base_fresh import base_fresh; print(json.dumps(base_fresh(sys.argv[1], ref=sys.argv[2], fetch=sys.argv[3] == '1')))";

pub use pg_worker_core::writer_families::python_command;

/// Run the canonical D-5661 gate on `git_ref` of `repo`; Err carries its one-line reason.
pub fn check_ref(
    repo: &str,
    git_ref: &str,
    fetch: bool,
    src_root: Option<&Path>,
) -> Result<(), String> {
    check_ref_with_lag(repo, git_ref, fetch, src_root, |_| false)
}

/// Check freshness and offer a review caller the pinned main tip on a cleanly measured lag.
pub(crate) fn check_ref_with_lag(
    repo: &str,
    git_ref: &str,
    fetch: bool,
    src_root: Option<&Path>,
    accept_lag: impl FnOnce(&str) -> bool,
) -> Result<(), String> {
    let result = python_command(src_root)
        .args(["-c", CHECK, repo, git_ref, if fetch { "1" } else { "0" }])
        .stdin(Stdio::null())
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| serde_json::from_slice::<Value>(&output.stdout).ok());
    match result {
        Some(result) if result["ok"] == true && result["reason"].is_null() => Ok(()),
        Some(result) if result["ok"] == false => {
            if lagged_main(&result, git_ref).is_some_and(accept_lag) {
                return Ok(());
            }
            // Keep the helper's reason verbatim, but preserve the one-line CLI
            // contract if its output is ever malformed.
            Err(result["reason"]
                .as_str()
                .filter(|reason| {
                    reason.starts_with("base_stale: ") && !reason.contains(['\r', '\n'])
                })
                .unwrap_or("base_stale: gate_unavailable")
                .to_owned())
        }
        _ => Err("base_stale: gate_unavailable".to_owned()),
    }
}

/// Return the pinned origin/main of an exact lag result, excluding fetch and Git failures.
fn lagged_main<'a>(result: &'a Value, head: &str) -> Option<&'a str> {
    let behind = result["behind"].as_u64().filter(|count| *count > 0)?;
    let origin = result["origin_sha"].as_str()?;
    (result["default_branch"] == "main"
        && result["base_sha"] == head
        && result["reason"] == format!("base_stale: behind={behind}")
        && pg_worker_core::lane_delete::valid_sha(origin))
    .then_some(origin)
}

pub fn run(repo: &str) -> i32 {
    match check_ref(repo, "HEAD", true, None) {
        Ok(()) => {
            println!("base_current");
            0
        }
        Err(reason) => {
            eprintln!("{reason}");
            1
        }
    }
}

/// Lag acceptance pins the measured head and rejects unrelated failures.
#[test]
fn lag_proof_uses_the_exact_head_and_positive_main_distance() {
    let origin = "a".repeat(40);
    let head = "b".repeat(40);
    let mut row = serde_json::json!({
        "ok": false, "default_branch": "main", "base_sha": head,
        "behind": 2, "origin_sha": origin, "reason": "base_stale: behind=2"
    });
    assert_eq!(lagged_main(&row, &head), Some(origin.as_str()));
    assert_eq!(lagged_main(&row, "HEAD"), None);
    row["reason"] = "base_stale: fetch_failed".into();
    assert_eq!(lagged_main(&row, &head), None);
}
