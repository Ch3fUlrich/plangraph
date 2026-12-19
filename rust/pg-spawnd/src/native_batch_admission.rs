//! Match native launch scope against durable run ownership, including remote receipts.
use crate::errors::{RefusalKind, ToolError};
use pg_spawnd::{lane_guard, record_file};
use pg_worker_core::{
    lockfile::{lock_with_retry, LockGuard},
    run::{record::run_dir, record_io::ensure_private_dir, review_signal::is_origin_copy},
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    path::Path,
    time::{Duration, Instant},
};

/// Serialize overlapping Rust submissions from this state directory through acknowledgement.
pub(crate) fn reserve(
    state: &Path,
    card: &Value,
    keys: &[String],
    timeout: Duration,
) -> Result<Vec<LockGuard>, ToolError> {
    let scopes: BTreeSet<_> = keys
        .iter()
        .map(String::as_str)
        .chain(card["push_ref"].as_str())
        .map(|scope| format!("{:x}", Sha256::digest(scope)))
        .collect();
    if scopes.is_empty() {
        return Ok(Vec::new());
    }
    let directory = state.join("native-batch-locks");
    let error = |reason| ToolError::Internal(format!("native batch admission lock: {reason}"));
    ensure_private_dir(&directory).map_err(|err| error(err.to_string()))?;
    let deadline = Instant::now()
        .checked_add(timeout)
        .ok_or_else(|| error("unsupported admission timeout".into()))?;
    scopes
        .into_iter()
        .map(|scope| {
            lock_with_retry(
                &directory.join(format!("{scope}.lock")),
                deadline.saturating_duration_since(Instant::now()),
                &mut rand::rng(),
            )
            .map_err(|err| error(err.to_string()))
        })
        .collect()
}

/// Check run scope before placement and again while the target registers the run.
pub(crate) fn check(state: &Path, card: &Value, keys: &[String]) -> Result<(), ToolError> {
    check_scope(state, card, keys).map_err(|refusal| ToolError::Refused {
        kind: RefusalKind::Lane(refusal.code),
        message: refusal.message,
        legs: vec![],
    })
}

/// Check the reconciled run scope with the same refusal type as local lane admission.
pub(crate) fn check_scope(
    state: &Path,
    card: &Value,
    keys: &[String],
) -> Result<(), lane_guard::Refusal> {
    let wanted_ref = card["push_ref"].as_str();
    if wanted_ref.is_none() && keys.is_empty() {
        return Ok(());
    }
    let unreadable = |name| lane_guard::Refusal {
        code: "lane_unreadable",
        message: format!("lane_unreadable: cannot verify batch ownership of {name}"),
    };
    for row in crate::records::checked_runs(state).map_err(unreadable)? {
        let id = row["run_id"].as_str().expect("checked run identity");
        if row["run_kind"] != "native-codex"
            || !matches!(row["role"].as_str(), None | Some("implement" | "writer" | "fix"))
            // The origin hands off its released queue row before the target registers.
            || (row["status"] == "queued" && row["origin_receipt"] == true && row["overflow_remote"] != true)
            || pg_worker_core::run_finished(&row).map_err(|_| unreadable(id.to_owned()))?
        {
            continue;
        }
        let directory = run_dir(state, id).map_err(|_| unreadable(id.to_owned()))?;
        let held_keys = lane_guard::record_keys(&row);
        let held_ref = wanted_ref
            .map(|reference| holds_ref(&row, &directory, reference))
            .transpose()
            .map_err(|()| unreadable(format!("{id} native request")))?;
        if keys.iter().any(|key| held_keys.contains(key)) || held_ref == Some(true) {
            return Err(lane_guard::Refusal {
                code: "duplicate_batch",
                message: format!("duplicate_batch: {id}"),
            });
        }
    }
    Ok(())
}

/// Older local writers stored their proposed push ref only in the private launch request.
fn holds_ref(record: &Value, directory: &Path, reference: &str) -> Result<bool, ()> {
    if crate::native_writer_host::admitted_push_ref(record) == Some(reference)
        || record["push_ref"] == reference
        || record["pushed"] == reference
    {
        return Ok(true);
    }
    if !record["push_ref"].is_null() || is_origin_copy(record) {
        return Ok(false);
    }
    match record_file::read_json(&directory.join("native-request.json")) {
        Ok(request)
            if request["record"]["run_id"] == record["run_id"] && request["card"].is_object() =>
        {
            Ok(request["card"]["push_ref"] == reference)
        }
        Err(record_file::ReadError::Missing) => Ok(false),
        _ => Err(()),
    }
}

/// Check a placement request which carries the card but no brief.
pub(crate) fn check_card(state: &Path, card: &Value) -> Result<(), ToolError> {
    let extra = crate::lane_admit::card_keys(card, std::env::var("PLANGRAPH_SPAWN_ITEM").ok());
    let keys = lane_guard::launch_keys("", &extra).map_err(crate::placement::parameter)?;
    check(state, card, &keys)
}

/// A contender can wait through the configured acknowledgement window.
#[test]
fn alpha_regression_batch_lock_serializes_overlapping_scope() {
    let state = tempfile::tempdir().unwrap();
    let card = serde_json::json!({});
    let keys = vec!["demo:ONE".to_owned()];
    let held = reserve(state.path(), &card, &keys, Duration::from_secs(1))
        .map_err(|error| error.into_error_data().message)
        .unwrap();
    assert!(reserve(state.path(), &card, &keys, Duration::ZERO).is_err());
    let colliding_scope = (0..4096)
        .map(|i| format!("demo:OTHER{i}"))
        .find(|scope| Sha256::digest(scope)[0] == Sha256::digest(&keys[0])[0])
        .unwrap();
    let other = reserve(state.path(), &card, &[colliding_scope], Duration::ZERO)
        .map_err(|error| error.into_error_data().message)
        .unwrap();
    assert_eq!(other.len(), 1);
    drop(held);
    let next = reserve(state.path(), &card, &keys, Duration::ZERO)
        .map_err(|error| error.into_error_data().message)
        .unwrap();
    assert_eq!(next.len(), 1);
}
