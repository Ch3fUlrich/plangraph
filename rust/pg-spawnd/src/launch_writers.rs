//! Resolve the writer exclusions for a bound review launch.
use super::{spawn_refused, ToolError};
use serde_json::Value;
use std::{
    path::Path,
    time::{Duration, Instant},
};

pub(super) type RepoMap = std::collections::BTreeMap<String, pg_worker_core::hosts::RepoEntry>;

/// Resolve each required writer source once before the launch adapter sees the card.
pub(super) fn prepare_writers(
    state: &Path,
    request: &Value,
    repos: &RepoMap,
) -> Result<Value, ToolError> {
    let mut request = request.clone();
    add_reviewed_run_writers(state, &mut request)?;
    add_registered_head_writers(&mut request, repos)?;
    add_local_head_writers(&mut request)?;
    Ok(request)
}

#[cfg(all(test, unix))]
pub(super) fn with_head_writers(request: &Value, repos: &RepoMap) -> Result<Value, ToolError> {
    let mut request = request.clone();
    add_registered_head_writers(&mut request, repos)?;
    Ok(request)
}

/// Supply the head writers for references the Python adapter cannot resolve.
fn add_registered_head_writers(request: &mut Value, repos: &RepoMap) -> Result<(), ToolError> {
    let reference = &request["card"]["diff_ref"];
    if request["role"] != "review" || reference.get("repo_id").is_none() {
        return Ok(());
    }
    // The Python adapter cannot resolve a registered ref, so an unresolved one must not launch
    // without the head writer's exclusion. The malformed value is never echoed.
    let diff = serde_json::from_value::<pg_worker_core::workspace::DiffRef>(reference.clone())
        .map_err(|_| crate::placement::parameter("invalid registered-repository diff_ref"))?;
    let repo = repos
        .get(&diff.repo_id)
        .ok_or_else(|| spawn_refused("unknown registered repository in diff_ref"))?;
    let writers = crate::prompt_git::head_writers(repo, &diff)
        .map_err(|_| spawn_refused("cannot read the Writer trailer of the registered head"))?;
    add_writers(request, writers);
    Ok(())
}

/// Keep the caller's exclusions alongside the writers determined from the pinned head.
fn add_writers(request: &mut Value, writers: Vec<String>) {
    let mut families = request["writer_families"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    for writer in writers {
        if !families.iter().any(|f| f == &Value::from(writer.as_str())) {
            families.push(Value::from(writer));
        }
    }
    request["writer_families"] = Value::Array(families);
}

/// Pin a local review ref before reading its trailers or rendering its payload.
fn add_local_head_writers(request: &mut Value) -> Result<(), ToolError> {
    let reference = &request["card"]["diff_ref"];
    if request["role"] != "review" || reference.is_null() || reference.get("repo_id").is_some() {
        return Ok(());
    }
    let repo = reference["repo"]
        .as_str()
        .map(Path::new)
        .filter(|path| path.is_absolute())
        .ok_or_else(|| crate::placement::parameter("missing local review repository"))?;
    let head = reference["head"].as_str();
    let pinned_part = request["defer_inline_diff"] == true;
    let head = if pinned_part {
        head.filter(|head| pg_worker_core::lane_delete::valid_sha(head))
            .ok_or_else(|| crate::placement::parameter("missing pinned local review head"))?
    } else {
        head.ok_or_else(|| crate::placement::parameter("missing local review head"))?
    };
    let unavailable = || {
        spawn_refused(if pinned_part {
            "cannot read the Writer trailer of the local head"
        } else {
            "cannot resolve the local review head"
        })
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut git = pg_worker_core::workspace_resolver::git_command(repo);
    git.args([
        "--no-replace-objects",
        "rev-parse",
        "--verify",
        "--end-of-options",
        &format!("{head}^{{commit}}"),
    ]);
    let (status, output) =
        pg_worker_core::workspace_resolver::git_output_until(&mut git, deadline, 1024)
            .map_err(|_| unavailable())?;
    let head = std::str::from_utf8(&output)
        .ok()
        .map(str::trim)
        .filter(|head| {
            status.success()
                && matches!(head.len(), 40 | 64)
                && head.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
        .ok_or_else(unavailable)?;
    let writers = crate::prompt_git::local_head_writers(repo, head, deadline)
        .map_err(|_| spawn_refused("cannot read the Writer trailer of the local head"))?;
    request["card"]["diff_ref"]["head"] = head.into();
    add_writers(request, writers);
    Ok(())
}

/// Carry the reviewed run's writer exclusions in the same snapshot as the launch request.
fn add_reviewed_run_writers(state: &Path, request: &mut Value) -> Result<(), ToolError> {
    if request["role"] != "review" || request["review_of"].is_null() {
        return Ok(());
    }
    let refused = || spawn_refused("cannot read writer families of the reviewed run");
    let id = request["review_of"].as_str().ok_or_else(refused)?;
    let dir = pg_worker_core::run::record::run_dir(state, id).map_err(|_| refused())?;
    let source =
        crate::records::read_record_file(&dir.join("record.json")).map_err(|_| refused())?;
    if source["run_id"] != id {
        return Err(spawn_refused("review_of record identity mismatch"));
    }
    let writers = match source.get("given_writer_families") {
        Some(Value::Array(writers)) if !writers.is_empty() => writers
            .iter()
            .filter(|value| !value.is_null())
            .map(|value| value.as_str().ok_or_else(refused))
            .collect::<Result<Vec<_>, _>>()?,
        None | Some(Value::Array(_) | Value::Null) => {
            vec![source["writer_family"].as_str().ok_or_else(refused)?]
        }
        Some(_) => return Err(refused()),
    };
    let writers: Vec<_> = writers
        .into_iter()
        .filter(|family| !family.trim().is_empty())
        .map(str::to_owned)
        .collect();
    if writers.is_empty() {
        return Err(refused());
    }
    add_writers(request, writers);
    // The adapter already receives the captured set, even if the source run changes later.
    request["review_of"] = Value::Null;
    Ok(())
}
