use pg_worker_core::run::supervise::FinishHook;
use std::{collections::BTreeMap, path::Path};

/// Reclaim only the adapter-owned Cargo target, leaving launch inputs and shared caches intact.
pub(crate) fn finishing(
    state: &Path,
    run_id: &str,
    env: &BTreeMap<String, String>,
    hook: FinishHook,
) -> FinishHook {
    #[cfg(unix)]
    if let Some((boundary, target, owned)) = private_target(state, run_id, env) {
        let state = state.to_path_buf();
        let cleanup = move |record: &mut pg_worker_core::run::record::RunRecord, survivors| {
            let reason = if survivors {
                Some("survivors")
            } else {
                let repo = record
                    .get("repo")
                    .and_then(serde_json::Value::as_str)
                    .map(Path::new);
                match pg_worker_core::cargo_cache::reclaim_finished_review_target_for(
                    &boundary,
                    &target,
                    &owned,
                    repo,
                    Some(&state),
                ) {
                    Ok(true) => None,
                    Ok(false) => Some("leased_or_changed"),
                    Err(_) => Some("guard_or_removal_failed"),
                }
            };
            if let Some(reason) = reason {
                let _ = record.push_event(serde_json::json!({
                    "event": "review_cargo_cleanup_skipped",
                    "reason": reason,
                }));
            }
            reason.is_none()
        };
        let finish_cleanup = cleanup.clone();
        return FinishHook::new(move |record, status| {
            let survivors = record
                .get("survivors")
                .is_some_and(|value| !value.is_null());
            finish_cleanup(record, survivors);
            hook.run(record, status)
        })
        .with_survivor_cleanup(move |record| {
            if cleanup(record, false) {
                let _ = record.push_event(serde_json::json!({
                    "event": "review_cargo_reclaimed_after_survivors",
                }));
            }
        });
    }
    #[cfg(not(unix))]
    let _ = (state, run_id, env);
    hook
}

#[cfg(unix)]
fn private_target(
    state: &Path,
    run_id: &str,
    env: &BTreeMap<String, String>,
) -> Option<(std::path::PathBuf, std::path::PathBuf, std::fs::Metadata)> {
    let boundary = state.canonicalize().ok()?.join("launch").join(run_id);
    let scratch = Path::new(env.get("CLAUDE_CODE_TMPDIR")?);
    let target = Path::new(env.get("CARGO_TARGET_DIR")?);
    if scratch.parent()? != boundary
        || !scratch
            .file_name()?
            .to_str()?
            .starts_with("plangraph-claude-review-")
        || target != scratch.join("cargo-target")
        || target.canonicalize().ok()? != target
    {
        return None;
    }
    let owned = target.symlink_metadata().ok()?;
    owned
        .is_dir()
        .then(|| (boundary, target.to_path_buf(), owned))
}
