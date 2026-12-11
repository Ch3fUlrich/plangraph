//! Serialize writer intake without modifying a writer checkout.
use super::{cut_gate, git};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

const ALPHA: &str = "refs/heads/alpha";
const GOOD: &str = "refs/heads/alpha-good";
const OUTBOX: &str = "refs/plangraph/alpha-outbox/";
const CHECK_BUDGET: Duration = Duration::from_secs(600);

#[derive(Serialize)]
pub(super) struct Intake {
    pub writer: String,
    pub before: String,
    pub alpha: String,
    pub state: &'static str,
    pub conflicts: Vec<String>,
    pub at: i64,
}

/// Resolve the committed head and keep it reachable before trying to lock alpha.
pub(super) fn integrate(repo: &Path, rev: &str) -> Result<Intake, String> {
    let writer = cut_gate::resolve("alpha", repo, rev)?;
    git::out(repo, &["update-ref", &format!("{OUTBOX}{writer}"), &writer])?;
    let common = PathBuf::from(git::out(
        repo,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?);
    let state = common.join("plangraph/alpha");
    std::fs::create_dir_all(&state).map_err(|error| error.to_string())?;
    let _lock = crate::atomic::lock_for(&state.join("intake"), Duration::from_secs(60))
        .map_err(|error| error.to_string())?;
    let present = git::out(repo, &["rev-parse", "--verify", ALPHA]).ok();
    let before = match &present {
        Some(tip) => tip.clone(),
        None => [
            "refs/remotes/origin/alpha",
            "refs/remotes/origin/main",
            "refs/heads/main",
        ]
        .iter()
        .find_map(|r| cut_gate::resolve("alpha", repo, r).ok())
        .ok_or("alpha: neither alpha nor main is available")?,
    };
    let mut row = Intake {
        writer,
        before: before.clone(),
        alpha: before,
        state: "already_integrated",
        conflicts: Vec::new(),
        at: chrono::Utc::now().timestamp(),
    };
    if !git::is_ancestor(repo, &row.writer, &row.before)? {
        let checkout = git::Checkout::new(repo, &row.before)?;
        let (commit, conflicts) = git::merge_with(
            checkout.path(),
            None,
            &row.writer,
            &format!("Integrate writer {}", row.writer),
            &chrono::Utc::now().to_rfc3339(),
            resolve_docs_map,
        )?;
        match commit {
            git::Merged::Clean { commit, .. } => {
                checkout.adopt_objects(&commit)?;
                row.alpha = commit;
                row.state = "integrated";
            }
            git::Merged::Conflict { .. } => {
                row.state = "conflict";
                row.conflicts = conflicts;
            }
        }
    }
    if row.state != "conflict" {
        let old = present
            .as_deref()
            .unwrap_or("0000000000000000000000000000000000000000");
        git::out(repo, &["update-ref", ALPHA, &row.alpha, old])?;
    }
    write(&state.join(format!("{}.json", row.writer)), &row)?;
    Ok(row)
}

/// Persist the exact head and outcome before letting the run be cleaned up.
fn write(path: &Path, value: &impl Serialize) -> Result<(), String> {
    let bytes = serde_json::to_vec(value).map_err(|error| error.to_string())?;
    pg_worker_core::run::record_io::atomic_write_private(path, &bytes)
        .map_err(|error| error.to_string())
}

/// Union the two sides of a .docs-map content conflict and preserve every other conflict.
fn resolve_docs_map(checkout: &Path, conflicts: &[String]) -> Result<bool, String> {
    if conflicts != [".docs-map"] {
        return Ok(false);
    }
    let ours = git::bytes(checkout, &["show", ":2:.docs-map"]);
    let theirs = git::bytes(checkout, &["show", ":3:.docs-map"]);
    let (Ok(ours), Ok(theirs)) = (ours, theirs) else {
        return Ok(false);
    };
    let mut seen = BTreeSet::new();
    let mut union = Vec::new();
    for line in ours
        .split(|b| *b == b'\n')
        .chain(theirs.split(|b| *b == b'\n'))
    {
        if seen.insert(line) && !line.is_empty() {
            union.extend_from_slice(line);
            union.push(b'\n');
        }
    }
    std::fs::write(checkout.join(".docs-map"), union).map_err(|error| error.to_string())?;
    git::out(checkout, &["add", "--", ".docs-map"])?;
    Ok(true)
}

/// Integrate a named writer head and return its recorded outcome.
pub(super) fn run(flags: &BTreeMap<String, String>) -> Result<Vec<String>, String> {
    let repo = flags.get("repo").ok_or("alpha: missing --repo")?;
    let head = flags.get("head").ok_or("alpha: missing --head")?;
    let repo = Path::new(repo);
    let row = integrate(repo, head)?;
    let mut result = json!(row);
    if flags.get("publish").is_some_and(|value| value == "yes") && row.state != "conflict" {
        match publish_and_check(repo, &row) {
            Ok(proof) => result["verification"] = proof,
            Err(error) => result["publication_error"] = json!(error),
        }
    }
    Ok(vec![result.to_string()])
}

/// Publish through normal Git hooks and check the joined tree outside the intake lock.
fn publish_and_check(repo: &Path, row: &Intake) -> Result<Value, String> {
    push(repo, ALPHA)?;
    git::delete_owned_ref(repo, &format!("{OUTBOX}{}", row.writer), &row.writer)?;
    let main = ["refs/remotes/origin/main", "refs/heads/main"]
        .iter()
        .find_map(|rev| cut_gate::resolve("alpha", repo, rev).ok())
        .ok_or("alpha: main is unavailable")?;
    let started = std::time::Instant::now();
    let proof = match checked_tree(repo, &main, &row.alpha, CHECK_BUDGET) {
        Ok(()) => {
            advance_good(repo, &main, &row.alpha)?;
            json!({"state": "green", "head": row.alpha})
        }
        Err(after) => {
            let before = checked_tree(
                repo,
                &main,
                &row.before,
                CHECK_BUDGET.saturating_sub(started.elapsed()),
            )
            .err();
            let state =
                if after.starts_with("fast-checks: failed:") && before.as_deref() == Some(&after) {
                    "inherited_red"
                } else {
                    "red"
                };
            json!({"state": state, "head": row.alpha, "before": before, "after": after})
        }
    };
    let common = git::out(
        repo,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    write(
        &Path::new(&common)
            .join("plangraph/alpha")
            .join(format!("{}.check.json", row.alpha)),
        &proof,
    )?;
    Ok(proof)
}

/// Run the checkout's affected verification in an owned scratch tree at an exact commit.
fn checked_tree(repo: &Path, main: &str, head: &str, budget: Duration) -> Result<(), String> {
    if budget.is_zero() {
        return Err("alpha check deadline exhausted".into());
    }
    let checkout = git::Checkout::new(repo, head)?;
    let executable = std::env::current_exe().map_err(|error| error.to_string())?;
    let mut cmd = Command::new(executable);
    cmd.current_dir(checkout.path())
        .args(["fast-checks", "--owned-worktree", "--base", main]);
    let run = pg_worker_core::host_command::capture(&mut cmd, budget)
        .map_err(|error| error.to_string())?;
    if run.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&run.stderr);
    Err(stderr
        .lines()
        .find(|line| line.starts_with("fast-checks: failed:"))
        .or_else(|| stderr.lines().rev().find(|line| !line.is_empty()))
        .unwrap_or("alpha check failed")
        .to_owned())
}

/// Advance alpha-good only to a newer green alpha ancestor that includes current main.
fn advance_good(repo: &Path, main: &str, head: &str) -> Result<(), String> {
    if !git::is_ancestor(repo, main, head)? {
        return Ok(());
    }
    let common = git::out(
        repo,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    let lock = crate::atomic::lock_for(
        &Path::new(&common).join("plangraph/alpha/intake"),
        Duration::from_secs(60),
    )
    .map_err(|error| error.to_string())?;
    let alpha = cut_gate::resolve("alpha", repo, ALPHA)?;
    if !git::is_ancestor(repo, head, &alpha)? {
        return Ok(());
    }
    let current = cut_gate::resolve("alpha", repo, GOOD).ok();
    if let Some(old) = current.as_deref() {
        if !git::is_ancestor(repo, old, head)? {
            return Ok(());
        }
    }
    git::out(
        repo,
        &[
            "update-ref",
            GOOD,
            head,
            current
                .as_deref()
                .unwrap_or("0000000000000000000000000000000000000000"),
        ],
    )?;
    drop(lock);
    push(repo, GOOD)
}

/// Push only the named integration ref, preserving the repository's normal hooks.
fn push(repo: &Path, reference: &str) -> Result<(), String> {
    let output = Command::new("git")
        .current_dir(repo)
        .args(["push", "origin", reference])
        .output()
        .map_err(|error| error.to_string())?;
    if output.status.success() {
        return Ok(());
    }
    Err(format!(
        "alpha: push {reference}: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    ))
}
