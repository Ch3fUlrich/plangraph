//! Generate and verify the trailers passed to the train's final merge.
use super::{build::part_base, cut_gate::py_lines, git, train::Manifest};
use pg_worker_core::lane_delete::valid_sha;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

type ReviewRuns = BTreeMap<u64, BTreeMap<String, String>>;

const PLAN_ITEMS: &str = r#"
import json, sys
from plangraph.keeper.evidence_git import plan_items
json.dump(sorted({key for message in json.load(sys.stdin) for key in plan_items(message)}), sys.stdout)
"#;

const VERIFY_SEATS: &str = r#"
import json, sys
from plangraph.keeper.evidence_spawner import SpawnerRecordAdapter
from plangraph.keeper.store_merge_locks import require_train_review
adapter = SpawnerRecordAdapter(sys.argv[1])
for key, run, head in json.load(sys.stdin):
    try:
        require_train_review(adapter, key, head, run)
    except (OSError, ValueError) as exc:
        sys.exit(f"{key} at {head}: {exc}")
"#;

fn keeper(
    python: &dyn Fn() -> Command,
    code: &str,
    args: &[&Path],
    input: &impl serde::Serialize,
) -> Result<Vec<u8>, String> {
    let payload = serde_json::to_vec(input).map_err(|e| e.to_string())?;
    let mut child = python()
        .args(["-B", "-P", "-c", code])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("keeper reader unavailable: {e}"))?;
    let wrote = child.stdin.take().unwrap().write_all(&payload);
    let output = child.wait_with_output().map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
    }
    wrote.map_err(|e| e.to_string())?;
    Ok(output.stdout)
}

fn plan_items(python: &dyn Fn() -> Command, messages: &[&str]) -> Result<BTreeSet<String>, String> {
    let output = keeper(python, PLAN_ITEMS, &[], &messages)
        .map_err(|e| format!("merge body: could not read Plan-Item trailers: {e}"))?;
    serde_json::from_slice(&output).map_err(|e| format!("merge body: invalid keeper output: {e}"))
}

fn lower_sha(sha: &str) -> bool {
    valid_sha(sha) && !sha.bytes().any(|byte| byte.is_ascii_uppercase())
}

fn qualified_key(key: &str) -> bool {
    key.split_once(':').is_some_and(|(project, item)| {
        [project, item].into_iter().all(|segment| {
            !segment.is_empty()
                && segment
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.'))
        })
    })
}

pub(super) fn run_cli(
    repo: &Path,
    manifest: &Manifest,
    records: &Path,
    runs: Option<ReviewRuns>,
    check: Option<&Path>,
    python: &dyn Fn() -> Command,
) -> Result<Vec<String>, String> {
    if manifest.parts.is_empty() || !lower_sha(&manifest.base) || !lower_sha(&manifest.train_sha) {
        return Err("merge body: expected a train with parts and full base and train heads".into());
    }
    if !git::is_ancestor(repo, &manifest.base, &manifest.train_sha)? {
        return Err(format!(
            "merge body: base {} is not an ancestor of train head {}",
            manifest.base, manifest.train_sha
        ));
    }
    let mut runs = runs.unwrap_or_default();
    let mut keys = BTreeSet::new();
    let mut citations = Vec::new();
    for part in &manifest.parts {
        if !lower_sha(&part.head)
            || !git::is_ancestor(repo, &part.head, &manifest.train_sha).unwrap_or(false)
        {
            return Err(format!(
                "merge body: invalid part head for #{}: {}",
                part.pr, part.head
            ));
        }
        part.receipt.check_for_part(part.pr, &part.head)?;
        if let Some(parent) = &part.parent {
            if !lower_sha(&parent.head)
                || !git::is_ancestor(repo, &parent.head, &part.head).unwrap_or(false)
            {
                return Err(format!(
                    "merge body: invalid parent head for #{}: {}",
                    part.pr, parent.head
                ));
            }
        }
        let from = part_base(repo, &manifest.base, part.parent.as_ref());
        let range = format!("{from}..{}", part.head);
        let messages = git::out(
            repo,
            &["log", "-z", "--format=%B", "--end-of-options", &range],
        )?;
        let part_keys = plan_items(python, &messages.split('\0').collect::<Vec<_>>())?;
        if part_keys.is_empty() {
            return Err(format!(
                "merge body: part #{} carries no Plan-Item in {range}",
                part.pr
            ));
        }
        let mut part_runs = runs.remove(&part.pr).unwrap_or_default();
        let single = part_keys.len() == 1;
        for key in part_keys {
            if !qualified_key(&key) {
                return Err(format!(
                    "merge body: part #{} needs a qualified Plan-Item, found {key:?}",
                    part.pr
                ));
            }
            let run = part_runs.remove(&key).or_else(|| {
                // A READY receipt can only be used for a single key. The keeper also verifies that binding below.
                single.then(|| part.receipt.run_id.clone())
            });
            let run = run
                .filter(|run| run.strip_prefix("run-").is_some_and(|id| !id.is_empty()))
                .ok_or_else(|| {
                    format!(
                        "merge body: part #{} has no seat run for {key} at {}",
                        part.pr, part.head
                    )
                })?;
            keys.insert(key.clone());
            citations.push((key, run, &part.head));
        }
        if let Some(key) = part_runs.keys().next() {
            return Err(format!(
                "merge body: review runs name unexpected item {key} for part #{}",
                part.pr
            ));
        }
    }
    if let Some(pr) = runs.keys().next() {
        return Err(format!(
            "merge body: review runs name unexpected part #{pr}"
        ));
    }

    keeper(python, VERIFY_SEATS, &[records], &citations)
        .map_err(|e| format!("merge body: seat refused: {e}"))?;
    let review_lines: Vec<_> = citations
        .iter()
        .map(|(key, run, head)| format!("Review-Run: {key} {run} {head}"))
        .collect();

    if let Some(path) = check {
        let body = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        check_body(&body, &keys, &review_lines, python)?;
        return Ok(vec![
            "merge body carries a witnessed Review-Run per item and part".into(),
        ]);
    }
    let mut lines: Vec<_> = keys.iter().map(|key| format!("Plan-Item: {key}")).collect();
    lines.extend(review_lines);
    Ok(vec![lines.join("\n")])
}

/// Require the body to carry each witnessed citation exactly once.
fn check_body(
    body: &str,
    keys: &BTreeSet<String>,
    review_lines: &[String],
    python: &dyn Fn() -> Command,
) -> Result<(), String> {
    // The forge supplies the subject separately. The keeper parses the complete commit message.
    let actual_keys = plan_items(python, &[&format!("Landing train\n\n{body}")])?;
    if let Some(key) = keys.difference(&actual_keys).next() {
        return Err(format!("merge body refused: missing Plan-Item: {key}"));
    }
    if let Some(key) = actual_keys.difference(keys).next() {
        return Err(format!("merge body refused: unexpected Plan-Item: {key}"));
    }

    let mut actual = BTreeSet::new();
    for line in py_lines(body)
        .into_iter()
        .filter(|line| line.starts_with("Review-Run:"))
        .map(|line| line.trim_end_matches([' ', '\t']))
    {
        if !actual.insert(line) {
            return Err(format!("merge body refused: duplicate {line}"));
        }
    }
    let expected: BTreeSet<_> = review_lines.iter().map(String::as_str).collect();
    if let Some(line) = expected.difference(&actual).next() {
        return Err(format!("merge body refused: missing {line}"));
    }
    if let Some(line) = actual.difference(&expected).next() {
        return Err(format!("merge body refused: unexpected {line}"));
    }
    Ok(())
}
