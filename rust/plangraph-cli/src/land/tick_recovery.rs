//! Recover an attributed Tests failure from a frozen, independently replayed train.
use super::tick_forge::Pull;
use super::train::{Manifest, PartIn};
use super::{build, deploy_derive, failure_attribution, git, go_verify, train_pace::ParkedPart};
use crate::ci_watch::github::{same_head_repository, Gh, Github};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

#[derive(Deserialize, Serialize)]
pub(super) struct Recovery {
    pub run: u64,
    pub attempt: u64,
    pub tests: BTreeSet<String>,
    pub dropped: Vec<ParkedPart>,
}

/// Supplement registrar input with exact open parts accepted after an empty review route.
pub(super) fn writer_checked_parts(
    gh: &mut Gh,
    batches: &BTreeMap<String, super::own_replay::NativeBatch>,
) -> Result<Vec<super::tick::Accepted>, String> {
    if !batches
        .values()
        .any(|batch| batch.checked_at.is_some() && batch.writer.is_some())
    {
        return Ok(Vec::new());
    }
    let rows = gh.pages("pulls?state=open&per_page=100", None)?;
    Ok(rows
        .iter()
        .filter_map(|pull| {
            if !same_head_repository(pull, &gh.repo)
                || pull["state"] != "open"
                || pull["head"]["ref"]
                    .as_str()
                    .is_none_or(|branch| !branch.starts_with("lane/"))
            {
                return None;
            }
            let pr = pull["number"].as_u64().filter(|n| *n > 0)?;
            let head = pull["head"]["sha"].as_str()?;
            let batch = batches.get(head)?;
            let writer = batch.writer.as_ref()?;
            Some(super::tick::Accepted {
                accepted_at: batch.checked_at?,
                part: PartIn {
                    pr,
                    head: head.to_owned(),
                    parent: None,
                    own_base: Some(batch.base.clone()),
                    receipt: super::train::PartReceipt {
                        head: head.to_owned(),
                        run_id: writer.clone(),
                        writer_run_id: Some(writer.clone()),
                    },
                },
            })
        })
        .collect())
}

/// Read the latest Tests run for the current same-repository train branch and head.
pub(super) fn latest(
    gh: &mut impl Github,
    slug: &str,
    pull: &Pull,
) -> Result<Option<Value>, String> {
    let rows = gh.page(
        &format!(
            "actions/workflows/tests.yml/runs?head_sha={}&event=pull_request&per_page=100",
            pull.head
        ),
        Some("workflow_runs"),
    )?;
    Ok(rows
        .into_iter()
        .filter(|row| {
            row["head_sha"] == pull.head
                && row["head_branch"] == pull.branch
                && row["event"] == go_verify::EVENT
                && row["path"] == go_verify::WORKFLOW_PATH
                && super::go_collect::repository_is(&row["repository"], slug)
                && super::go_collect::repository_is(&row["head_repository"], slug)
                && row["pull_requests"].as_array().is_none_or(|prs| {
                    prs.is_empty() || prs.iter().any(|pr| pr["number"] == pull.number)
                })
                && !row["display_title"]
                    .as_str()
                    .is_some_and(|title| title.starts_with("PR metadata check "))
        })
        .filter_map(|row| Some((row["id"].as_u64()?, row)))
        .max_by_key(|(id, _)| *id)
        .map(|(_, row)| row))
}

/// Bind failure evidence to the manifest and keep only uniquely implicated stacks.
pub(super) fn recover(
    gh: &mut impl Github,
    repo: &Path,
    home: &Path,
    slug: &str,
    manifest: &Manifest,
    row: &Value,
    protected: &[String],
) -> Result<Option<(Recovery, Vec<PartIn>)>, String> {
    if row["status"] != "completed" || row["conclusion"] != "failure" {
        return Ok(None);
    }
    let run = row["id"]
        .as_u64()
        .filter(|id| *id > 0)
        .ok_or("tick: missing run ID")?;
    let attempt = row["run_attempt"]
        .as_u64()
        .filter(|id| *id > 0)
        .ok_or("tick: missing run attempt")?;
    let included = manifest.parts.iter().map(PartIn::from).collect::<Vec<_>>();
    build::verify_manifest_with(repo, manifest, &included, &[], protected)?;
    let tests = failure_attribution::attempt_tests(gh, manifest, run, attempt)?;
    if tests.is_empty()
        || !tests
            .iter()
            .all(|test| crate::ci_watch::train_reds::replayable(test))
    {
        return Ok(None);
    }
    // CI Watch owns the first failed-job rerun for a configured flake.
    if attempt == 1 {
        let flakes = crate::ci_watch::configured_flakes(repo)?;
        if tests.iter().any(|test| flakes.contains_key(test)) {
            return Ok(None);
        }
    }
    let heads = manifest
        .parts
        .iter()
        .map(|part| (part.pr, part.head.as_str()))
        .collect();
    let part_failures = crate::ci_watch::open_heads::part_failure_owners(home, slug, &heads)?;
    let Some((drop, remaining)) =
        failure_attribution::attribute(repo, manifest, &tests, &part_failures)?
    else {
        return Ok(None);
    };
    let mut dropped = Vec::new();
    for part in manifest.parts.iter().filter(|part| drop.contains(&part.pr)) {
        let items = part_items(repo, &manifest.base, part)?;
        dropped.push(ParkedPart {
            pr: part.pr,
            head: part.head.clone(),
            train: manifest.train_sha.clone(),
            writer_run: part.receipt.writer_run_id.clone(),
            part_receipt: part.receipt.clone(),
            tests: tests.clone(),
            log: format!("Tests run {run} attempt {attempt}"),
            items,
        });
    }
    Ok(Some((
        Recovery {
            run,
            attempt,
            tests,
            dropped,
        },
        remaining,
    )))
}

/// Recover a part's declared items from its original reviewed range.
pub(super) fn part_items(
    repo: &Path,
    train_base: &str,
    part: &super::train::Part,
) -> Result<BTreeSet<String>, String> {
    let base = part
        .own_base
        .as_deref()
        .unwrap_or_else(|| build::part_base(repo, train_base, part.parent.as_ref()));
    let range = format!("{base}..{}", part.head);
    let log = git::out(repo, &["log", "--no-merges", "--format=%B", &range])?;
    Ok(deploy_derive::trailers(&log, "Plan-Item")
        .into_iter()
        .collect())
}

/// Record each evicted batch and its declared items in the tick output.
pub(super) fn report(source: &Pull, replacement: Option<&Pull>, recovery: &Recovery) -> String {
    json!({"tick":"recovered_red","source":source,"replacement":replacement,
        "run":recovery.run,"attempt":recovery.attempt,"evicted":recovery.dropped})
    .to_string()
}

/// Require the exact recovery notice on an unmerged closed train.
pub(super) fn retired(row: &Value, pull: &Pull, recovery: &Recovery) -> bool {
    row["state"] == "closed"
        && row["merged"] == false
        && row["body"]
            .as_str()
            .is_some_and(|body| retired_by_recovery(body, pull, recovery))
}

/// Recognize the exact notice written atomically with this recovery's source closure.
pub(super) fn retired_by_recovery(body: &str, source: &Pull, recovery: &Recovery) -> bool {
    body.lines().any(|line| {
        let Ok(notice) = serde_json::from_str::<Value>(line) else {
            return false;
        };
        let Ok(replacement) = serde_json::from_value::<Option<Pull>>(notice["replacement"].clone())
        else {
            return false;
        };
        report(source, replacement.as_ref(), recovery) == line
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A manual closure and a closure of a different attempt cannot resume this recovery.
    #[test]
    fn red_retirement_requires_its_exact_recovery_notice() {
        let pull = Pull {
            number: 7,
            branch: "land/train-fixture".into(),
            head: "a".repeat(40),
        };
        let recovery = Recovery {
            run: 9,
            attempt: 2,
            tests: BTreeSet::new(),
            dropped: Vec::new(),
        };
        let notice = report(&pull, None, &recovery);
        assert!(!retired_by_recovery("Closed manually", &pull, &recovery));
        assert!(retired_by_recovery(
            &format!("Original PR body\n\n{notice}"),
            &pull,
            &recovery
        ));
        assert!(!retired_by_recovery(
            &notice,
            &pull,
            &Recovery {
                attempt: 3,
                ..recovery
            }
        ));
    }
}

/// A fork or another PR cannot supersede the train's own run for the same SHA.
#[test]
fn tick_tests_run_must_bind_the_train_repository_and_pull() {
    struct Forge(Vec<Value>);
    impl Github for Forge {
        fn pages(&mut self, _: &str, _: Option<&str>) -> Result<Vec<Value>, String> {
            unreachable!()
        }
        fn page(&mut self, _: &str, key: Option<&str>) -> Result<Vec<Value>, String> {
            assert_eq!(key, Some("workflow_runs"));
            Ok(self.0.clone())
        }
        fn log(&mut self, _: u64) -> Result<String, String> {
            unreachable!()
        }
        fn rerun(&mut self, _: u64) -> Result<(), String> {
            unreachable!()
        }
    }
    let pull = Pull {
        number: 7,
        branch: "land/train-fixture".into(),
        head: "a".repeat(40),
    };
    let slug = "owner/repository";
    let exact = json!({
        "id":11,"head_branch":pull.branch,"head_sha":pull.head,
        "event":go_verify::EVENT,"path":go_verify::WORKFLOW_PATH,
        "head_repository":{"full_name":slug},"repository":{"full_name":slug},
        "pull_requests":[{"number":7}],
    });
    let mut fork = exact.clone();
    fork["id"] = json!(12);
    fork["head_repository"]["full_name"] = json!("fork/repository");
    let mut elsewhere = exact.clone();
    elsewhere["id"] = json!(13);
    elsewhere["repository"]["full_name"] = json!("another/repository");
    let mut unrelated = exact.clone();
    unrelated["id"] = json!(14);
    unrelated["pull_requests"][0]["number"] = json!(9);
    let mut forge = Forge(vec![unrelated, elsewhere, fork, exact.clone()]);
    assert_eq!(latest(&mut forge, slug, &pull).unwrap(), Some(exact));
}
