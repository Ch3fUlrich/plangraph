//! `plangraph land-train finish`: close a landed train in one step.
//!
//! From the merged train PR it reads the head, the merge commit and the green tests run of the head,
//! and the `GO-KEYS` from the train commits (the keeper's own `train_trailer_keys`, excluding the
//! previous main). It writes the GO row (decisions log and changelog line of the router data
//! repository, next free `D-<n>`), checks the cell with the keeper's `go-row check`, opens the data
//! PR from a temporary worktree, waits for its checks and merges it, then writes one deploy
//! evidence row per `--deploy` and runs `close-merged <key> D-<n> --apply` for every key.
//! A rerun resumes: a row already on the data main is reused, a pushed row branch is merged, and a
//! key the keeper shows done is skipped, so a train never gets a second row or decision id.
//! A dry run (the default) does every read and the `go-row check`, and prints what `--apply` writes.
use super::finish_row::{self as row, Go, CHANGELOG, DECISIONS_LOG};
use crate::wait::{Options, Outcome};
use crate::wait_ci::{latest_run, Run};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

pub const USAGE: &str = "plangraph land-train finish --pr N --previous-main SHA --data-repo DIR [--repo DIR] [--deploy host=H,unit=U[,is_active=active|installed]]... [--note TEXT] [--by TEXT] [--project NAME] [--keeper-router CMD] [--keeper-l1 CMD] [--data-workflow FILE] [--data-deadline SECS] [--apply]\n  keeper commands also come from PG_LAND_KEEPER_ROUTER / PG_LAND_KEEPER_L1 (split on spaces)";
const BASE: &str = "main";
const TESTS_WORKFLOW: &str = "tests.yml";

pub struct Finish {
    pub pr: u64,
    pub previous_main: String,
    pub repo: PathBuf,
    pub data_repo: PathBuf,
    pub deploys: Vec<Value>,
    pub note: Option<String>,
    pub by: String,
    pub project: Option<String>,
    pub keeper_router: Vec<String>,
    pub keeper_l1: Vec<String>,
    pub data_workflow: String,
    pub data_deadline: Duration,
    pub apply: bool,
}

/// Everything `finish` does outside its own memory, so that a test can stand in for GitHub,
/// the keeper and the clock while git runs for real.
pub trait Host {
    /// Run `command`: its stdout, or its first error line when it fails.
    fn run(&mut self, command: Command) -> Result<String, String>;
    /// The newest tests run of `head` on `branch` of `slug`.
    fn tests_run(&mut self, slug: &str, branch: &str, head: &str) -> Result<Option<Run>, String>;
    /// Wait for the checks of pull request `pr` of `slug` (`plangraph wait ci`).
    fn wait_pr(&mut self, slug: &str, pr: u64, workflow: &str, deadline: Duration) -> Outcome;
    /// UTC `HH:MM` now.
    fn time(&self) -> String;
}

pub struct RealHost;

impl Host for RealHost {
    fn run(&mut self, mut command: Command) -> Result<String, String> {
        let out = command.output().map_err(|e| format!("{command:?}: {e}"))?;
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        if out.status.success() {
            return Ok(stdout);
        }
        let stderr = String::from_utf8_lossy(&out.stderr);
        let first = |t: &str| {
            t.lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .map(str::to_owned)
        };
        Err(first(&stderr)
            .or_else(|| first(&stdout))
            .unwrap_or_else(|| format!("{:?} failed", command.get_program())))
    }
    fn tests_run(&mut self, slug: &str, branch: &str, head: &str) -> Result<Option<Run>, String> {
        let options = Options {
            repo: Some(slug.to_owned()),
            workflow: TESTS_WORKFLOW.into(),
            ..Options::default()
        };
        latest_run(&options, branch, head, Duration::from_secs(120))
    }
    fn wait_pr(&mut self, slug: &str, pr: u64, workflow: &str, deadline: Duration) -> Outcome {
        let options = Options {
            pr: Some(pr.to_string()),
            repo: Some(slug.to_owned()),
            workflow: workflow.to_owned(),
            deadline: Some(deadline),
            ..Options::default()
        };
        match crate::wait_ci::run_ci(&options) {
            Ok((outcome, _, _)) => outcome,
            Err(detail) => Outcome::Error { detail },
        }
    }
    fn time(&self) -> String {
        chrono::Utc::now().format("%H:%M").to_string()
    }
}

/// The delivered `Plan-Item` keys of `head` not in `exclude`, read by the keeper's own reader.
const TRAIN_KEYS: &str = r#"
import json, sys
from plangraph.keeper.evidence_git import GitAdapter
from plangraph.keeper.evidence_pr import train_trailer_keys
try:
    delivered, _deferred = train_trailer_keys(GitAdapter(), sys.argv[1], sys.argv[2], [sys.argv[3]])
except (RuntimeError, ValueError) as exc:
    raise SystemExit(str(exc)) from None
json.dump(delivered, sys.stdout)
"#;

/// The raised keeper Postgres schema version of `head` above `exclude`, or `null`.
const TRAIN_MIGRATION: &str = r#"
import json, sys
from plangraph.keeper.evidence_git import GitAdapter
from plangraph.keeper.evidence_pr import train_migration_rise
json.dump(train_migration_rise(GitAdapter(), sys.argv[1], sys.argv[2], [sys.argv[3]]), sys.stdout)
"#;

fn git(dir: &Path, args: &[&str]) -> Command {
    let mut command = Command::new("git");
    command.arg("-C").arg(dir).args(args);
    command
}

fn gh(args: &[&str]) -> Command {
    let mut command = Command::new("gh");
    command.args(args);
    command
}

fn keeper(cmd: &[String], args: &[&str]) -> Command {
    let mut command = Command::new(&cmd[0]);
    command.args(&cmd[1..]).args(args);
    command
}

fn slug_of(host: &mut dyn Host, dir: &Path) -> Result<String, String> {
    let url = host.run(git(dir, &["remote", "get-url", "origin"]))?;
    crate::ci_watch::github::repository(&url)
}

fn json(text: &str, what: &str) -> Result<Value, String> {
    serde_json::from_str(text).map_err(|_| format!("{what}: invalid JSON"))
}

/// What the reads found: enough to write the row.
struct Landed {
    slug: String,
    data_slug: String,
    head: String,
    merge: String,
    run: u64,
    keys: Vec<String>,
    migration: Option<u32>,
}

fn read_landed(f: &Finish, host: &mut dyn Host) -> Result<Landed, String> {
    let slug = slug_of(host, &f.repo)?;
    let data_slug = slug_of(host, &f.data_repo)?;
    let pr = f.pr.to_string();
    let view = host.run(gh(&[
        "pr",
        "view",
        &pr,
        "--repo",
        &slug,
        "--json",
        "state,headRefName,headRefOid,baseRefName,mergeCommit",
    ]))?;
    let view = json(&view, "gh pr view")?;
    if view["state"] != "MERGED" || view["baseRefName"] != BASE {
        return Err(format!(
            "PR #{pr} is not merged into {BASE}: state {}",
            view["state"]
        ));
    }
    let (Some(branch), Some(head), Some(merge)) = (
        view["headRefName"].as_str(),
        view["headRefOid"].as_str(),
        view["mergeCommit"]["oid"].as_str(),
    ) else {
        return Err(format!("PR #{pr}: gh shows no head or merge commit"));
    };
    let run = match host.tests_run(&slug, branch, head)? {
        Some(run) if run.status == "completed" && run.conclusion == "success" => run.id,
        Some(run) => {
            return Err(format!(
                "CI of head {head} is not green: run={} status={} conclusion={}",
                run.id, run.status, run.conclusion
            ))
        }
        None => return Err(format!("no tests run on head {head}")),
    };
    let run_py = |host: &mut dyn Host, script: &str| {
        let mut python = crate::base_fresh::python_command(Some(&f.repo));
        python
            .args(["-B", "-P", "-c", script])
            .arg(&f.repo)
            .args([head, f.previous_main.as_str()]);
        host.run(python)
    };
    let keys: Vec<String> = serde_json::from_str(&run_py(host, TRAIN_KEYS)?)
        .map_err(|_| "train keys: invalid keeper output".to_string())?;
    if keys.is_empty() {
        return Err(format!("no Plan-Item keys in {}..{head}", f.previous_main));
    }
    let migration: Option<u32> = serde_json::from_str(&run_py(host, TRAIN_MIGRATION)?)
        .map_err(|_| "train migration: invalid keeper output".to_string())?;
    Ok(Landed {
        slug,
        data_slug,
        head: head.into(),
        merge: merge.into(),
        run,
        keys,
        migration,
    })
}

pub fn finish(f: &Finish, host: &mut dyn Host) -> Result<Vec<String>, String> {
    let landed = read_landed(f, host)?;
    let project = match &f.project {
        Some(project) => project.clone(),
        None => landed
            .slug
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .to_owned(),
    };
    host.run(git(&f.data_repo, &["fetch", "-q", "origin", BASE]))?;
    let show = |host: &mut dyn Host, path: &str| {
        host.run(git(
            &f.data_repo,
            &["show", &format!("origin/{BASE}:{path}")],
        ))
    };
    let log = show(host, DECISIONS_LOG)?;
    let changelog = show(host, CHANGELOG)?;
    // A rerun continues where an earlier run stopped: never a second row for the same train. A
    // pushed row whose D-id another row took on main meanwhile is written again with a fresh one.
    let mut stale = None;
    let found = match resume::find_row(&log, f.pr, &landed.head) {
        Some((decision, cell)) => Some((decision, cell, Stage::Merged)),
        None => match resume::pushed_row(host, &f.data_repo, f.pr, &landed.head)? {
            Some((decision, _, Stage::Pushed { branch, .. }))
                if resume::taken(&log, &changelog, decision) =>
            {
                stale = Some((decision, branch));
                None
            }
            other => other,
        },
    };
    let (decision, cell, stage) = match found {
        Some(found) => found,
        None => {
            let decision = row::next_decision(&[&log, &changelog]);
            let time = host.time();
            let go = Go {
                pr: f.pr,
                head: &landed.head,
                merge: &landed.merge,
                ci_run: landed.run,
                keys: &landed.keys,
                note: f.note.as_deref(),
                migration: landed.migration,
                by: &f.by,
                time: &time,
            };
            let cell = row::go_cell(&go);
            let stage = Stage::New {
                table_row: row::table_row(decision, &project, &cell),
                line: row::changelog_line(decision, &project, &go),
                stale,
            };
            (decision, cell, stage)
        }
    };
    let repo = f.repo.to_string_lossy();
    let check = host.run(keeper(
        &f.keeper_router,
        &[
            "go-row",
            "check",
            "--repo",
            &repo,
            "--head",
            &landed.head,
            "--exclude",
            &f.previous_main,
            "--row",
            &cell,
        ],
    ));
    // A refusal exits non-zero: its answer is the error text.
    let answer = check.unwrap_or_else(|refusal| refusal);
    if answer.trim() != "accept" {
        return Err(format!(
            "go-row check refused D-{decision}: {}",
            answer.trim()
        ));
    }
    let mut lines = vec![format!(
        "{} D-{decision} GO #{} keys={} ({})",
        if f.apply { "APPLY" } else { "DRY-RUN" },
        f.pr,
        landed.keys.len(),
        stage.word()
    )];
    match &stage {
        Stage::New {
            table_row, line, ..
        } => {
            lines.push(format!("row: {table_row}"));
            lines.push(format!("changelog: {line}"));
        }
        _ => lines.push(format!("cell: {cell}")),
    }
    lines.push("go-row check: accept".into());
    if !f.apply {
        if !matches!(stage, Stage::Merged) {
            lines.push(format!(
                "would merge the row through a {} PR once {} is green",
                landed.data_slug, f.data_workflow
            ));
        }
        for key in &landed.keys {
            lines.push(format!(
                "would close {key} with D-{decision} unless it is done"
            ));
        }
        return Ok(lines);
    }
    let merged = match &stage {
        Stage::New {
            table_row,
            line,
            stale,
        } => {
            let branch = format!("land/d{decision}-go-{}", f.pr);
            let row = data::DataRow {
                slug: &landed.data_slug,
                branch: &branch,
                decision,
                table_row,
                line,
            };
            let pr = data::land_row(f, host, &row)?;
            if let Some((_, old)) = stale {
                if let Some(closed) = data::close_open_pr(host, &landed.data_slug, old)? {
                    lines.push(format!("closed stale data PR #{closed} ({old})"));
                }
            }
            Some((pr, branch))
        }
        Stage::Pushed { branch, head } => {
            let pr = data::merge_pr(f, host, &landed.data_slug, branch, decision, head)?;
            Some((pr, branch.clone()))
        }
        Stage::Merged => None,
    };
    if let Some((data_pr, branch)) = merged {
        lines.push(format!(
            "merged {} PR #{data_pr} ({branch})",
            landed.data_slug
        ));
    }
    let mut failed = false;
    for key in &landed.keys {
        let done = match resume::key_done(f, host, key) {
            Ok(true) => Ok(format!("already done {key}")),
            Ok(false) => close_key(f, host, key, decision),
            Err(error) => Err(error),
        };
        failed |= done.is_err();
        lines.push(done.unwrap_or_else(|e| format!("FAIL {key}: {e}")));
    }
    if failed {
        return Err(lines.join("\n"));
    }
    Ok(lines)
}

/// Deploy evidence rows (l1 role), then `close-merged` (router role) for one key.
fn close_key(f: &Finish, host: &mut dyn Host, key: &str, decision: u64) -> Result<String, String> {
    for deploy in &f.deploys {
        let reference = deploy.to_string();
        host.run(keeper(
            &f.keeper_l1,
            &["evidence", key, "--kind", "deploy", "--ref", &reference],
        ))
        .map_err(|e| format!("deploy evidence: {e}"))?;
    }
    let id = format!("D-{decision}");
    let out = host
        .run(keeper(
            &f.keeper_router,
            &["close-merged", key, &id, "--apply"],
        ))
        .map_err(|e| format!("close-merged: {e}"))?;
    Ok(format!(
        "closed {key}: {}",
        out.lines().next().unwrap_or("").trim()
    ))
}

#[path = "finish_data.rs"]
mod data;
#[path = "finish_resume.rs"]
mod resume;
use resume::Stage;
#[cfg(test)]
#[path = "finish_flow_tests.rs"]
mod flow_tests;
#[cfg(test)]
#[path = "finish_tests.rs"]
mod tests;
