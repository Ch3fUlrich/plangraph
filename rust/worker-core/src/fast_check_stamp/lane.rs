//! Managed transport of an exact lane head and its designated receipt.

use super::{fast_check_stamp, full_oid, git, local_receipt_ref, object_id, receipt_blob};
use super::{receipt_ref_for, require_object_type, text_is_green};
use std::path::Path;

fn branch_ref(target: &str) -> String {
    if target.starts_with("refs/") {
        target.to_owned()
    } else {
        format!("refs/heads/{target}")
    }
}

/// Whether a full ref names a lane branch.
pub fn is_lane_target(target: &str) -> bool {
    target
        .strip_prefix("refs/heads/lane/")
        .is_some_and(|name| !name.is_empty())
}

fn lane_ref(repo: &Path, target: &str) -> Result<String, String> {
    let target = branch_ref(target);
    if !is_lane_target(&target) {
        return Err(format!("expected a lane branch, got {target}"));
    }
    git(repo, &["check-ref-format", &target]).map_err(|e| e.to_string())?;
    Ok(target)
}

fn local_green_receipt(repo: &Path, head: &str) -> Result<String, String> {
    if !full_oid(head) {
        return Err(format!("expected a full head object ID, got {head}"));
    }
    require_object_type(repo, head, "commit")?;
    let _lock = crate::worktree::mutation_lock(repo).map_err(|e| e.to_string())?;
    let stamp = fast_check_stamp(repo, head).map_err(|e| e.to_string())?;
    let record =
        std::fs::read_to_string(stamp).map_err(|e| format!("no shared receipt for {head}: {e}"))?;
    if !text_is_green(&record, head) {
        return Err(format!("shared receipt of {head} is not green"));
    }
    let oid = object_id(repo, &local_receipt_ref(head))?;
    if receipt_blob(repo, &oid, Some(head))? != record.as_bytes() {
        return Err(format!(
            "receipt object {oid} differs from the shared receipt of {head}"
        ));
    }
    Ok(oid)
}

/// Push a full head, atomically with its matching local green receipt for a lane.
/// The caller supplies its Git runner so the push uses the normal hooks and environment.
pub fn push_with_receipt(
    repo: &Path,
    head: &str,
    target: &str,
    mut run: impl FnMut(&[&str]) -> Result<String, String>,
) -> Result<(), String> {
    let target = branch_ref(target);
    let lane_update = format!("{head}:{target}");
    if !is_lane_target(&target) {
        return run(&["push", "origin", &lane_update]).map(|_| ());
    }
    let target = lane_ref(repo, &target)?;
    let receipt = local_green_receipt(repo, head)?;
    let designated = receipt_ref_for(&target);

    // The lease must come from the push destination, which can differ from the fetch URL.
    let urls = run(&["remote", "get-url", "--push", "--all", "origin"])?;
    let urls: Vec<_> = urls.lines().collect();
    let [url] = urls.as_slice() else {
        return Err("managed lane push requires one origin push destination".into());
    };
    let advertised =
        run(&["ls-remote", "--refs", "--", url, &target, &designated]).map_err(|_| {
            format!("could not read {target} and its receipt from the origin push destination")
        })?;
    let advertised_oid = |reference: &str| {
        advertised
            .lines()
            .filter_map(|row| row.split_once('\t'))
            .find_map(|(oid, name)| (name == reference).then_some(oid))
            .unwrap_or_default()
    };
    let old_receipt = advertised_oid(&designated);
    if advertised_oid(&target) == head {
        // Git omits up-to-date branches from pre-push input. A retry may confirm the same pair,
        // but it cannot replace a receipt by pushing it alone.
        return if old_receipt == receipt {
            Ok(())
        } else {
            Err(format!(
                "{target} already points to {head} with a different or missing receipt"
            ))
        };
    }

    let lease = format!("--force-with-lease={designated}:{old_receipt}");
    let receipt_update = format!("{receipt}:{designated}");
    run(&[
        "--no-replace-objects",
        "push",
        "--atomic",
        "--no-follow-tags",
        &lease,
        "origin",
        &lane_update,
        &receipt_update,
    ])
    .map(|_| ())
}

/// Fetch the named lane and its designated receipt from origin in one transaction.
/// Only the freshly fetched pair can satisfy this check.
pub fn fetch_lane_receipt(repo: &Path, head: &str, target: &str) -> Result<(), String> {
    if !full_oid(head) {
        return Err(format!("expected a full head object ID, got {head}"));
    }
    let target = lane_ref(repo, target)?;
    let designated = receipt_ref_for(&target);
    let scope = format!(
        "refs/plangraph/receipt-fetch/{:032x}",
        rand::random::<u128>()
    );
    let lane_ref = format!("{scope}/head");
    let receipt_ref = format!("{scope}/receipt");
    git(
        repo,
        &[
            "fetch",
            "--atomic",
            "--no-tags",
            "--no-write-fetch-head",
            "--refmap=",
            "origin",
            &format!("{target}:{lane_ref}"),
            &format!("{designated}:{receipt_ref}"),
        ],
    )
    .map_err(|e| e.to_string())?;
    let validate = || {
        let actual = object_id(repo, &lane_ref)?;
        if actual != head {
            return Err(format!("{target} is at {actual}, expected {head}"));
        }
        require_object_type(repo, head, "commit")?;
        let receipt = object_id(repo, &receipt_ref)?;
        super::notes_commit_green(repo, &receipt, Some(head))
    };
    let result = validate();
    let cleanup = [&lane_ref, &receipt_ref]
        .map(|reference| git(repo, &["update-ref", "-d", reference]).map_err(|e| e.to_string()));
    result?;
    for removed in cleanup {
        removed?;
    }
    Ok(())
}
