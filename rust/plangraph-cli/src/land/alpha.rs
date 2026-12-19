//! Serialize writer intake without modifying a writer checkout.
use super::join_check::JOINED_DEADLINE;
use super::{cut_gate, git};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

const ALPHA: &str = "refs/heads/alpha";
const ORIGIN_ALPHA: &str = "refs/remotes/origin/alpha";
const ORIGIN_MAIN: &str = "refs/remotes/origin/main";
const GOOD: &str = "refs/heads/alpha-good";
const OUTBOX: &str = "refs/plangraph/alpha-outbox/";

#[derive(Serialize)]
pub(super) struct Intake {
    pub writer: String,
    pub before: String,
    pub alpha: String,
    pub state: &'static str,
    pub conflicts: Vec<String>,
    pub at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    publication_error: Option<String>,
}

#[derive(Clone, Copy)]
enum Target<'a> {
    Local,
    Published,
    MainCatchUp(&'a str),
}

/// Resolve the committed head and keep it reachable before trying to lock alpha.
pub(super) fn integrate(repo: &Path, rev: &str) -> Result<Intake, String> {
    integrate_from(repo, rev, Target::Local)
}

/// Pin the input and serialize the merge and durable report under the alpha intake lock.
fn integrate_from(repo: &Path, rev: &str, target: Target<'_>) -> Result<Intake, String> {
    let writer = cut_gate::resolve("alpha", repo, rev)?;
    git::out(repo, &["update-ref", &format!("{OUTBOX}{writer}"), &writer])?;
    let (state, _lock) = lock_intake(repo)?;
    integrate_locked(repo, &state, writer, target)
}

/// Serialize reading the branch, merging, and publishing against other local intake calls.
fn lock_intake(repo: &Path) -> Result<(PathBuf, std::fs::File), String> {
    let common = PathBuf::from(git::out(
        repo,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?);
    let state = common.join("plangraph/alpha");
    std::fs::create_dir_all(&state).map_err(|error| error.to_string())?;
    let lock = crate::atomic::lock_for(&state.join("intake"), Duration::from_secs(60))
        .map_err(|error| error.to_string())?;
    Ok((state, lock))
}

/// Prefer queued local intake only when it contains the published alpha.
fn alpha_tip(repo: &Path, local: Option<&str>, published: String) -> Result<String, String> {
    match local {
        Some(local) if git::is_ancestor(repo, &published, local)? => Ok(local.to_owned()),
        _ => Ok(published),
    }
}

/// Merge a pinned input while the caller owns the intake lock.
fn integrate_locked(
    repo: &Path,
    state: &Path,
    writer: String,
    target: Target<'_>,
) -> Result<Intake, String> {
    let present = git::out(repo, &["rev-parse", "--verify", ALPHA]).ok();
    let before = match target {
        Target::Local => present
            .clone()
            .or_else(|| cut_gate::resolve("alpha", repo, ORIGIN_ALPHA).ok()),
        Target::Published => match refresh_published_alpha(repo)? {
            Some(remote) => Some(alpha_tip(repo, present.as_deref(), remote)?),
            None => present.clone(),
        },
        Target::MainCatchUp(published) => {
            Some(alpha_tip(repo, present.as_deref(), published.to_owned())?)
        }
    };
    let before = before
        .or_else(|| {
            [ORIGIN_MAIN, "refs/heads/main"]
                .iter()
                .find_map(|r| cut_gate::resolve("alpha", repo, r).ok())
        })
        .ok_or("alpha: neither alpha nor main is available")?;
    let mut row = Intake {
        writer,
        before: before.clone(),
        alpha: before,
        state: "already_integrated",
        conflicts: Vec::new(),
        at: chrono::Utc::now().timestamp(),
        publication_error: None,
    };
    if !git::is_ancestor(repo, &row.writer, &row.before)? {
        let checkout = git::Checkout::new(repo, &row.before)?;
        let (commit, conflicts) = git::merge_with(
            checkout.path(),
            None,
            &row.writer,
            &format!("Integrate writer {}", row.writer),
            &chrono::Utc::now().to_rfc3339(),
            |dir, conflicts| {
                if matches!(target, Target::MainCatchUp(_))
                    && super::alpha_main::equivalent(dir, &row.before, &row.writer, conflicts)?
                {
                    super::alpha_main::retain_alpha(dir, conflicts)?;
                    Ok(true)
                } else {
                    resolve_docs_map(dir, conflicts)
                }
            },
        )?;
        match commit {
            git::Merged::Clean { commit, .. } => {
                for warning in pg_worker_core::writer_docs_map::validate_merge(
                    checkout.path(),
                    &[&row.before, &row.writer],
                    &commit,
                )? {
                    eprintln!("alpha: warning: {warning}");
                }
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
    if row.state != "conflict"
        && present
            .as_deref()
            .map(|old| git::is_ancestor(repo, old, &row.alpha))
            .transpose()?
            .unwrap_or(true)
    {
        let old = present
            .as_deref()
            .unwrap_or("0000000000000000000000000000000000000000");
        git::out(repo, &["update-ref", ALPHA, &row.alpha, old])?;
    }
    let receipt = state.join(format!("{}.json", row.writer));
    write(&receipt, &row)?;
    if !matches!(target, Target::Local) && row.state != "conflict" {
        row.publication_error = publish_intake(repo, &row).err();
        if row.publication_error.is_some() {
            write(&receipt, &row)?;
        }
    }
    Ok(row)
}

/// Fetch the published alpha and its upstream main, if alpha has been created.
fn refresh_published_alpha(repo: &Path) -> Result<Option<String>, String> {
    let present = origin_git(repo, &["ls-remote", "--heads", "origin", ALPHA])?;
    if present.is_empty() {
        return Ok(None);
    }
    origin_git(
        repo,
        &[
            "fetch",
            "--no-write-fetch-head",
            "origin",
            &format!("+{ALPHA}:{ORIGIN_ALPHA}"),
            &format!("+refs/heads/main:{ORIGIN_MAIN}"),
        ],
    )?;
    cut_gate::resolve("alpha", repo, ORIGIN_ALPHA).map(Some)
}

/// A timer tick brings the published alpha forward even when main's CI is pending.
pub(super) fn sync_main(repo: &Path) -> Result<Option<Intake>, String> {
    let (state, _lock) = lock_intake(repo)?;
    let Some(alpha) = refresh_published_alpha(repo)? else {
        return Ok(None);
    };
    let main = cut_gate::resolve("alpha", repo, ORIGIN_MAIN)?;
    if git::is_ancestor(repo, &main, &alpha)? {
        return Ok(None);
    }
    git::out(repo, &["update-ref", &format!("{OUTBOX}{main}"), &main])?;
    let row = integrate_locked(repo, &state, main, Target::MainCatchUp(&alpha))?;
    if let Some(error) = &row.publication_error {
        return Err(error.clone());
    }
    Ok(Some(row))
}

/// Persist the exact head and outcome before letting the run be cleaned up.
fn write(path: &Path, value: &impl Serialize) -> Result<(), String> {
    let bytes = serde_json::to_vec(value).map_err(|error| error.to_string())?;
    pg_worker_core::run::record_io::atomic_write_private(path, &bytes)
        .map_err(|error| error.to_string())
}

/// Combine independent additions to a conflicted .docs-map without discarding edits.
fn resolve_docs_map(checkout: &Path, conflicts: &[String]) -> Result<bool, String> {
    if conflicts != [".docs-map"] {
        return Ok(false);
    }
    let read = |stage| {
        String::from_utf8(git::bytes(
            checkout,
            &["show", &format!(":{stage}:.docs-map")],
        )?)
        .map_err(|error| error.to_string())
    };
    let (Ok(base), Ok(ours), Ok(theirs)) = (read(1), read(2), read(3)) else {
        return Ok(false);
    };
    let base: BTreeSet<_> = base.lines().filter(|line| !line.is_empty()).collect();
    let ours_lines: BTreeSet<_> = ours.lines().collect();
    let theirs_lines: BTreeSet<_> = theirs.lines().collect();
    if !base.is_subset(&ours_lines) || !base.is_subset(&theirs_lines) {
        return Ok(false);
    }
    let ours_additions = added_mappings(&ours_lines, &base);
    let theirs_additions = added_mappings(&theirs_lines, &base);
    if ours_additions.iter().any(|(path, ours)| {
        theirs_additions
            .get(path)
            .is_some_and(|theirs| ours != theirs)
    }) {
        return Ok(false);
    }
    let mut seen = BTreeSet::new();
    let mut union = String::new();
    for line in ours.lines().chain(theirs.lines()) {
        if !line.is_empty() && seen.insert(line) {
            union.push_str(line);
            union.push('\n');
        }
    }
    std::fs::write(checkout.join(".docs-map"), union).map_err(|error| error.to_string())?;
    git::out(checkout, &["add", "--", ".docs-map"])?;
    Ok(true)
}

/// Identify which source mappings a side added, retaining multiple deliberate destinations.
fn added_mappings<'a>(
    side: &BTreeSet<&'a str>,
    base: &BTreeSet<&'a str>,
) -> BTreeMap<&'a str, BTreeSet<&'a str>> {
    let mut mappings = BTreeMap::<_, BTreeSet<_>>::new();
    for line in side.difference(base) {
        if let Some((source, target)) = line
            .split_once("->")
            .filter(|(source, _)| !source.trim_start().starts_with('#'))
        {
            mappings
                .entry(source.trim())
                .or_default()
                .insert(target.trim());
        }
    }
    mappings
}

/// Integrate a named writer head and return its recorded outcome.
pub(super) fn run(home: &Path, flags: &BTreeMap<String, String>) -> Result<Vec<String>, String> {
    let repo = flags.get("repo").ok_or("alpha: missing --repo")?;
    let head = flags.get("head").ok_or("alpha: missing --head")?;
    let repo = Path::new(repo);
    let publish = flags.get("publish").is_some_and(|value| value == "yes");
    let row = if publish {
        integrate_from(repo, head, Target::Published)?
    } else {
        integrate(repo, head)?
    };
    let mut result = json!(row);
    if publish && row.state != "conflict" && row.publication_error.is_none() {
        match verify_published(home, repo, &row) {
            Ok(proof) => result["verification"] = proof,
            Err(error) => result["publication_error"] = json!(error),
        }
    }
    Ok(vec![result.to_string()])
}

/// Publish the merged commit and release the writer pin only after the push succeeds.
fn publish_intake(repo: &Path, row: &Intake) -> Result<(), String> {
    push(repo, &format!("{}:{ALPHA}", row.alpha))?;
    git::delete_owned_ref(repo, &format!("{OUTBOX}{}", row.writer), &row.writer)
}

/// Check the exact published tree outside the intake lock.
fn verify_published(home: &Path, repo: &Path, row: &Intake) -> Result<Value, String> {
    let main = ["refs/remotes/origin/main", "refs/heads/main"]
        .iter()
        .find_map(|rev| cut_gate::resolve("alpha", repo, rev).ok())
        .ok_or("alpha: main is unavailable")?;
    let started = std::time::Instant::now();
    let origin = git::out(repo, &["remote", "get-url", "origin"])?;
    let slug = crate::ci_watch::github::repository(&origin)?;
    let recurring = crate::ci_watch::train_regressions(home, &slug)?;
    let checked = |head, budget| {
        super::join_check::dispatch(home, &slug, ALPHA, &main, head, budget, &recurring)
    };
    let proof = match checked(&row.alpha, JOINED_DEADLINE) {
        Ok(()) => {
            advance_good(repo, &row.alpha)?;
            json!({"state": "green", "head": row.alpha})
        }
        Err(after) => {
            let before = checked(
                &row.before,
                JOINED_DEADLINE.saturating_sub(started.elapsed()),
            )
            .err();
            let ids = |text: &str| {
                crate::ci_watch::logs::failures(text)
                    .into_keys()
                    .filter(|name| name != "<job-failure>")
                    .collect::<BTreeSet<_>>()
            };
            let after_ids = ids(&after);
            let state = if !after_ids.is_empty()
                && before.as_ref().is_some_and(|text| ids(text) == after_ids)
            {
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

/// Advance alpha-good only to a newer green alpha ancestor that includes current main.
fn advance_good(repo: &Path, head: &str) -> Result<(), String> {
    let common = git::out(
        repo,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    let lock = crate::atomic::lock_for(
        &Path::new(&common).join("plangraph/alpha/intake"),
        Duration::from_secs(60),
    )
    .map_err(|error| error.to_string())?;
    let Some(alpha) = refresh_published_alpha(repo)? else {
        return Ok(());
    };
    let main = cut_gate::resolve("alpha", repo, ORIGIN_MAIN)?;
    if !git::is_ancestor(repo, &main, head)? || !git::is_ancestor(repo, head, &alpha)? {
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
    origin_git(repo, &["push", "origin", reference]).map(drop)
}

/// Talk to the remote through the host's configured Git authentication and hooks.
fn origin_git(repo: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let output = Command::new("git")
        .current_dir(repo)
        .args(args)
        .output()
        .map_err(|error| error.to_string())?;
    if output.status.success() {
        return Ok(output.stdout);
    }
    Err(format!(
        "alpha: git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    ))
}
