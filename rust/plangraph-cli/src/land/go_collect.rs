//! Assemble an exact-head GO evidence file from GitHub, the decision ledger and verified local artifacts.
use super::go_verify::{
    self, Approval, Ci, DeltaAcceptance, Evidence, GoJob, KeeperSchema, Observed, Replay,
    DISPATCH_EVENT, EVENT, WORKFLOW_PATH,
};
use super::main_state::{Answer, Job, State};
use super::{chain, main_gh};
use crate::ci_watch::github::{self, Github};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Clone, Copy)]
pub(super) struct Target<'a> {
    pub(super) repo: &'a str,
    pub(super) pr: u64,
    pub(super) run: u64,
    pub(super) attempt: u32,
    pub(super) publisher: u64,
}

pub(super) struct Local {
    pub(super) replay: Replay,
    pub(super) tree: String,
    pub(super) workflow_sha256: String,
    pub(super) approvals: Vec<Approval>,
    pub(super) delta: Option<DeltaAcceptance>,
    pub(super) changed_paths: Vec<String>,
    pub(super) main: Answer,
    pub(super) keeper_schema: KeeperSchema,
}

/// Collect under two source observations and reject identity changes before publishing.
pub(super) fn collect(
    gh: &mut impl Github,
    target: Target<'_>,
    read_local: impl FnOnce(&Observed) -> Result<Local, String>,
) -> Result<Evidence, String> {
    let (observed, branch) = observe(gh, target, false)?;
    let path = format!("actions/runs/{}", target.run);
    let latest = gh.value(&path)?;
    let latest_attempt = attempt_number(&latest)?;
    check_run(&latest, target, &observed.pr_head, &branch)?;
    if target.attempt > latest_attempt {
        return Err("requested CI attempt has not run".into());
    }
    let attempt = gh.value(&format!("{path}/attempts/{}", target.attempt))?;
    check_run(&attempt, target, &observed.pr_head, &branch)?;
    if attempt_number(&attempt)? != target.attempt || attempt["event"] != latest["event"] {
        return Err("CI attempt identity drift".into());
    }

    let local = read_local(&observed)?;
    if local.replay.train_sha != observed.pr_head
        || (!local.main.tip.is_empty() && local.main.tip != observed.main_tip)
        || (local.main.state == State::Green && local.main.tip.is_empty())
    {
        return Err("local proof identity drift from the observed GitHub refs".into());
    }
    let ci = collect_ci(
        gh,
        target,
        &observed.pr_head,
        latest_attempt,
        &local,
        &attempt,
    )?;
    let latest_now = gh.value(&path)?;
    check_run(&latest_now, target, &observed.pr_head, &branch)?;
    if latest_now["event"] != latest["event"]
        || attempt_number(&latest_now)? != latest_attempt
        || observe(gh, target, false)? != (observed.clone(), branch)
    {
        return Err("GitHub source identity drift while collecting GO evidence".into());
    }

    Ok(Evidence {
        repo: observed.repo.clone(),
        pr: observed.pr,
        base: local.replay.base.clone(),
        head: observed.pr_head.clone(),
        tree: local.tree,
        manifest: local.replay.manifest.clone(),
        observed,
        replay: local.replay,
        ci,
        approvals: local.approvals,
        delta: local.delta,
        changed_paths: local.changed_paths,
        grants: Vec::new(),
        main: local.main.state,
        keeper_schema: local.keeper_schema,
    })
}

/// Read the PR and main from GitHub and bind the head to a branch of the same repository.
fn observe(
    gh: &mut impl Github,
    target: Target<'_>,
    require_open: bool,
) -> Result<(Observed, String), String> {
    let pull = gh.value(&format!("pulls/{}", target.pr))?;
    if pull["number"].as_u64() != Some(target.pr)
        || pull["base"]["ref"] != "main"
        || !repository_is(&pull["base"]["repo"], target.repo)
        || !github::same_head_repository(&pull, target.repo)
        || require_open && pull["state"] != "open"
    {
        return Err("PR repository or base identity drift".into());
    }
    let branch = pull["head"]["ref"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("PR has no head ref")?;
    let main = gh.value("git/ref/heads/main")?;
    let sha = |v: &Value| {
        v.as_str()
            .filter(|s| chain::full_sha(s))
            .map(str::to_owned)
            .ok_or("GitHub ref has no full SHA")
    };
    Ok((
        Observed {
            repo: target.repo.into(),
            pr: target.pr,
            pr_head: sha(&pull["head"]["sha"])?,
            pr_base: sha(&pull["base"]["sha"])?,
            main_tip: sha(&main["object"]["sha"])?,
        },
        branch.into(),
    ))
}

/// Read a positive Actions attempt number without truncating it.
pub(super) fn attempt_number(run: &Value) -> Result<u32, String> {
    run["run_attempt"]
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .filter(|n| *n > 0)
        .ok_or_else(|| "missing or invalid CI attempt number".into())
}

/// Confirm that the latest successful attempt ran on the open candidate at current main.
pub(super) fn green_candidate(
    gh: &mut impl Github,
    target: Target<'_>,
    latest: &Value,
    head: &str,
    main: &str,
    branch: &str,
) -> Result<bool, String> {
    if check_run(latest, target, head, branch).is_err()
        || attempt_number(latest)? != target.attempt
        || latest["status"] != "completed"
        || latest["conclusion"] != "success"
    {
        return Ok(false);
    }
    if latest["event"] == DISPATCH_EVENT {
        let (tier, jobs) = collect_jobs(gh, target, head)?;
        let mut refusals = Vec::new();
        go_verify::full_jobs(
            &main_gh::matrix_from_toml(main_gh::MATRIX)?,
            &tier,
            &jobs,
            &mut refusals,
        );
        if !refusals.is_empty() {
            return Ok(false);
        }
        let live = gh.value(&format!("actions/runs/{}", target.run))?;
        if check_run(&live, target, head, branch).is_err()
            || live["event"] != DISPATCH_EVENT
            || attempt_number(&live)? != target.attempt
            || live["status"] != "completed"
            || live["conclusion"] != "success"
        {
            return Ok(false);
        }
    }
    let (observed, live_branch) = observe(gh, target, true)?;
    Ok(observed.pr_head == head
        && observed.pr_base == main
        && observed.main_tip == main
        && live_branch == branch)
}

/// Check the identity of an Actions run or attempt against the exact PR head.
fn check_run(run: &Value, target: Target<'_>, head: &str, branch: &str) -> Result<(), String> {
    let wrong_pr = run["pull_requests"].as_array().is_some_and(|prs| {
        !prs.is_empty()
            && !prs
                .iter()
                .any(|pr| pr["number"].as_u64() == Some(target.pr))
    });
    if run["id"].as_u64() != Some(target.run)
        || !repository_is(&run["repository"], target.repo)
        || !repository_is(&run["head_repository"], target.repo)
        || run["head_sha"] != head
        || run["head_branch"] != branch
        || run["path"] != WORKFLOW_PATH
        || !matches!(run["event"].as_str(), Some(EVENT | DISPATCH_EVENT))
        || wrong_pr
    {
        return Err("CI run repository, PR, head or workflow identity drift".into());
    }
    Ok(())
}

/// GitHub names repositories case-insensitively.
pub(super) fn repository_is(value: &Value, repo: &str) -> bool {
    value["full_name"]
        .as_str()
        .is_some_and(|name| name.eq_ignore_ascii_case(repo))
}

/// Read only jobs of the selected attempt and classify its runner tier.
fn collect_jobs(
    gh: &mut impl Github,
    target: Target<'_>,
    head: &str,
) -> Result<(String, Vec<GoJob>), String> {
    let endpoint = format!(
        "actions/runs/{}/attempts/{}/jobs?per_page=100",
        target.run, target.attempt
    );
    let mut jobs = BTreeMap::new();
    for row in gh.pages(&endpoint, Some("jobs"))? {
        let id = row["id"]
            .as_u64()
            .filter(|id| *id > 0)
            .ok_or("CI job has no valid id")?;
        if row["run_id"].as_u64() != Some(target.run)
            || attempt_number(&row)? != target.attempt
            || row["head_sha"] != head
        {
            return Err(format!("CI job identity drift for job {id}"));
        }
        let name = row["name"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or("CI job has no name")?;
        let observed = Job {
            name: main_gh::job_name(name),
            conclusion: row["conclusion"].as_str().map(str::to_owned),
            partial_log: false,
            tests: vec![],
        };
        let own_runner = row["labels"]
            .as_array()
            .is_some_and(|labels| labels.iter().any(|label| label == "self-hosted"));
        match jobs.entry(id) {
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert((observed, own_runner));
            }
            std::collections::btree_map::Entry::Occupied(mut entry) => {
                let (old, old_runner) = entry.get_mut();
                if old.name != observed.name
                    || *old_runner != own_runner
                    || (old.conclusion.is_some()
                        && observed.conclusion.is_some()
                        && old.conclusion != observed.conclusion)
                {
                    return Err(format!("conflicting CI job identity {id}"));
                }
                if old.conclusion.is_none() {
                    old.conclusion = observed.conclusion;
                }
            }
        }
    }
    let (jobs, own_runner): (Vec<_>, Vec<_>) = jobs.into_values().unzip();
    let tier = main_gh::tier_by(&jobs, |index, _| own_runner[index]);
    Ok((
        tier,
        jobs.into_iter()
            .map(|job| GoJob {
                name: job.name,
                conclusion: job.conclusion,
                attempt: target.attempt,
            })
            .collect(),
    ))
}

/// An exact-head full dispatch checks out that commit. Historical PR runs require a tree witness.
fn collect_ci(
    gh: &mut impl Github,
    target: Target<'_>,
    head: &str,
    latest_attempt: u32,
    local: &Local,
    attempt: &Value,
) -> Result<Ci, String> {
    let (tier, jobs) = collect_jobs(gh, target, head)?;
    let event = attempt["event"].as_str().ok_or("CI attempt lacks event")?;
    let tested = if event == DISPATCH_EVENT {
        attempt["status"] == "completed" && attempt["conclusion"] == "success"
    } else {
        let statuses = gh.pages(&format!("commits/{head}/statuses?per_page=100"), None)?;
        super::ci_full::attempts(&statuses, &local.tree, target.publisher)
            .get(&target.run)
            .and_then(|runs| runs.get(&target.attempt))
            .is_some_and(|(_, passed)| *passed)
    };
    let tree = if tested {
        local.tree.clone()
    } else {
        String::new()
    };
    Ok(Ci {
        repo: target.repo.into(),
        workflow: WORKFLOW_PATH.into(),
        workflow_sha256: local.workflow_sha256.clone(),
        event: event.into(),
        run_id: target.run,
        attempt: target.attempt,
        latest_attempt,
        head: head.into(),
        tree,
        tier,
        jobs,
    })
}

#[cfg(test)]
#[path = "go_collect_tests.rs"]
mod tests;
