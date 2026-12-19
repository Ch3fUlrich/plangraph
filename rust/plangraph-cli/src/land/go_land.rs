//! The scheduled computed-GO consumer. The existing land command owns the merge and its journal.
use super::go_verify::{self, Evidence, Pins};
use crate::ci_watch::github::{Gh, Github};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Clone, Copy)]
pub(super) enum Mode {
    Shadow,
    Apply,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    proof: BTreeMap<String, String>,
    land: Option<Land>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Land {
    batch: String,
    approval: PathBuf,
    go_row: Option<PathBuf>,
}

/// Accept only a published computed GO that agrees with every field of the live evidence.
pub(super) fn step(
    evidence: &Evidence,
    pins: &Pins,
    mode: Mode,
    at: i64,
    land: &mut impl FnMut(&Evidence) -> Result<(), String>,
) -> Result<Value, String> {
    let refusals = go_verify::verify_computed(evidence, pins);
    if !refusals.is_empty() {
        let details = refusals
            .iter()
            .map(|r| format!("{}: {}", r.code, r.detail))
            .collect::<Vec<_>>()
            .join("; ");
        return Err(format!(
            "computed GO for #{} at {} refused: {details}",
            evidence.pr, evidence.head
        ));
    }
    let outcome = match mode {
        Mode::Shadow => "would_land",
        Mode::Apply => {
            land(evidence)?;
            "landed"
        }
    };
    Ok(
        json!({"command":"computed-go-landing", "outcome":outcome, "at":at,
        "repo":evidence.repo, "pr":evidence.pr, "base":evidence.observed.main_tip,
        "head":evidence.head, "tree":evidence.tree, "run":evidence.ci.run_id,
        "attempt":evidence.ci.attempt}),
    )
}

/// Run a fresh replay, delta-seat validation and source read before the timer considers landing.
pub(super) fn run(
    home: &Path,
    repo: &Path,
    path: &Path,
    apply: bool,
) -> Result<Option<String>, String> {
    let data = match std::fs::read(path) {
        Ok(data) => data,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("computed GO landing request: {error}")),
    };
    let started = std::time::Instant::now();
    let at = chrono::Utc::now().timestamp();
    let result = run_request(home, repo, &data, apply);
    let mut record = match &result {
        Ok(value) => value.clone(),
        Err(error) => json!({"command":"computed-go-landing", "outcome":"refused",
            "at":at, "reason":error}),
    };
    record["duration_ms"] = json!(started.elapsed().as_millis() as u64);
    crate::site::record(home, record.clone());
    result.map(|_| Some(record.to_string()))
}

/// Bind scheduled inputs to the verifier and place its output in an invocation-private directory.
fn run_request(home: &Path, repo: &Path, data: &[u8], apply: bool) -> Result<Value, String> {
    let request: Request =
        serde_json::from_slice(data).map_err(|e| format!("landing request: {e}"))?;
    let allowed = [
        "manifest",
        "parts",
        "open",
        "freeze",
        "result",
        "resolution-log",
        "protected",
        "pr",
        "ci-run",
        "attempt",
        "data-repo",
        "item",
        "review-run",
    ];
    let mut args = vec!["go-collect".into()];
    for (key, value) in request.proof {
        if !allowed.contains(&key.as_str()) {
            return Err(format!("unexpected computed GO proof argument {key}"));
        }
        args.extend([format!("--{key}"), value]);
    }
    let scratch = tempfile::tempdir().map_err(|e| e.to_string())?;
    let evidence_file = scratch.path().join("evidence.json");
    let evidence_arg = evidence_file.to_str().ok_or("invalid evidence path")?;
    args.extend([
        "--repo".into(),
        repo.to_str().ok_or("invalid checkout path")?.into(),
        "--evidence-out".into(),
        evidence_arg.into(),
    ]);
    let python = || crate::base_fresh::python_command(None);
    super::cli::run_inner(home, &args, &python)?;
    let evidence: Evidence = super::cli::read(evidence_arg)?;
    let pull = Gh {
        repo: evidence.repo.clone(),
    }
    .value(&format!("pulls/{}", evidence.pr))?;
    if pull["state"] != "open"
        || pull["draft"] != false
        || pull["head"]["sha"] != evidence.head
        || pull["base"]["ref"] != "main"
        || pull["base"]["sha"] != evidence.observed.main_tip
    {
        return Err(format!(
            "computed GO for #{} at {} no longer names the open train",
            evidence.pr, evidence.head
        ));
    }
    let mode = if apply && request.land.is_some() {
        Mode::Apply
    } else {
        Mode::Shadow
    };
    step(
        &evidence,
        &Pins::protected()?,
        mode,
        chrono::Utc::now().timestamp(),
        &mut |candidate| {
            merge(
                repo,
                request
                    .land
                    .as_ref()
                    .ok_or("no landing command configured")?,
                candidate,
            )
        },
    )
}

/// Delegate to the guarded land command with an approval snapshot for the computed head.
fn merge(repo: &Path, land: &Land, evidence: &Evidence) -> Result<(), String> {
    if land.batch.len() > 48
        || !land
            .batch
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        || !land
            .batch
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err("invalid landing batch name".into());
    }
    let common = super::git::out(
        repo,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    let saved = Path::new(&common)
        .join("merge-batch")
        .join(format!("{}.json", land.batch));
    let state: Value = super::cli::read(saved.to_str().ok_or("invalid landing state path")?)?;
    let (batch_pr, batch_head) = batch_candidate(repo, &state, evidence)?;
    let approval =
        std::fs::read_to_string(&land.approval).map_err(|e| format!("landing approval: {e}"))?;
    let expected = format!("HEAD: {batch_head}");
    let approved = approval
        .lines()
        .rev()
        .filter(|line| !line.trim().is_empty())
        .nth(1);
    if approved.map(str::trim_end) != Some(expected.as_str()) {
        return Err(format!(
            "landing approval does not bind batch head {batch_head}"
        ));
    }
    let scratch = tempfile::tempdir().map_err(|e| e.to_string())?;
    let approval_file = scratch.path().join("approval.txt");
    std::fs::write(&approval_file, approval).map_err(|e| e.to_string())?;
    let mut command = crate::base_fresh::python_command(None);
    command
        .current_dir(repo)
        .args([
            "tools/merge_batch.py",
            "land",
            "--name",
            &land.batch,
            "--batch-pr",
            &batch_pr.to_string(),
            "--approval",
        ])
        .arg(approval_file);
    if evidence.keeper_schema.head > evidence.keeper_schema.base {
        let row = land.go_row.as_deref().ok_or("missing migration GO row")?;
        let row = std::fs::read_to_string(row).map_err(|e| format!("migration GO row: {e}"))?;
        if row.contains("EXCEPTION:main-red-fix") {
            return Err("computed landing requires green main".into());
        }
        let path = scratch.path().join("migration-go.txt");
        std::fs::write(&path, row).map_err(|e| e.to_string())?;
        command.arg("--go-row").arg(path);
    }
    let result = pg_worker_core::host_command::capture(&mut command, Duration::from_secs(7200))
        .map_err(|e| format!("land command: {e}"))?;
    if !result.status.success() {
        let stderr = String::from_utf8_lossy(&result.stderr);
        let reason = stderr
            .lines()
            .rfind(|line| !line.trim().is_empty())
            .unwrap_or("no diagnostic");
        return Err(format!(
            "land command for #{} exited {}: {reason}",
            evidence.pr, result.status,
        ));
    }
    Ok(())
}

/// Bind the computed train as a recorded part of the pushed batch with the tested tree.
pub(super) fn batch_candidate<'a>(
    repo: &Path,
    state: &'a Value,
    evidence: &Evidence,
) -> Result<(u64, &'a str), String> {
    let refusal = || {
        format!(
            "landing batch does not bind computed GO for #{} at {}",
            evidence.pr, evidence.head
        )
    };
    let pr = state["pr"]
        .as_u64()
        .filter(|pr| *pr > 0)
        .ok_or_else(refusal)?;
    let head = state["head"]
        .as_str()
        .filter(|head| super::chain::full_sha(head))
        .ok_or_else(refusal)?;
    let part_matches = state["merged"].as_array().is_some_and(|parts| {
        parts
            .iter()
            .any(|part| part["pr"] == evidence.pr && part["head"] == evidence.head)
    });
    if state["repo"] != evidence.repo
        || state["status"] != "pushed"
        || state["base"] != "main"
        || state["base_head"] != evidence.observed.main_tip
        || !part_matches
        || !super::git::is_ancestor(repo, &evidence.head, head)?
        || super::git::out(repo, &["rev-parse", &format!("{head}^{{tree}}")])? != evidence.tree
    {
        return Err(refusal());
    }
    Ok((pr, head))
}
