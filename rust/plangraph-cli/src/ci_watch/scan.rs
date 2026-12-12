use super::*;
use crate::wait_ci::verified_non_test_run;

/// An open pull request's head commit, and what a run needs to be matched to it.
struct Head {
    pr: u64,
    owner_only: bool,
    branch: String,
    /// The repository the head branch lives in (differs from the base for a fork).
    source: Option<String>,
}

/// The pull requests (or main) a run belongs to. A push to main is main's alone, whatever pull requests
/// share its commit. Any other run belongs to the pull requests it names (`pull_requests`); a run that
/// names none belongs to the one pull request on its commit whose head branch and head repository it ran
/// on (both repositories known and equal), and to none when that is not exactly one (two forks can share a
/// branch name and a commit).
fn targets_of(
    run: &Value,
    sha: &str,
    event: &str,
    heads: &BTreeMap<String, Vec<Head>>,
) -> Vec<(Option<u64>, bool)> {
    if run["head_branch"] == "main" && event != "pull_request" && event != "pull_request_target" {
        return vec![(None, false)];
    }
    let on_commit: &[Head] = heads.get(sha).map_or(&[], Vec::as_slice);
    let named: Vec<u64> = run["pull_requests"]
        .as_array()
        .map(|prs| prs.iter().filter_map(|pr| pr["number"].as_u64()).collect())
        .unwrap_or_default();
    let chosen: Vec<&Head> = if !named.is_empty() {
        on_commit
            .iter()
            .filter(|head| named.contains(&head.pr))
            .collect()
    } else {
        let ran_in = run["head_repository"]["full_name"].as_str();
        let same: Vec<&Head> = on_commit
            .iter()
            .filter(|head| {
                run["head_branch"].as_str() == Some(head.branch.as_str())
                    // Both repositories must be known and equal: a run or a pull request that does not
                    // say where its branch lives cannot be matched to a branch name alone.
                    && matches!((ran_in, head.source.as_deref()), (Some(ran), Some(source)) if ran == source)
            })
            .collect();
        if same.len() == 1 {
            same
        } else {
            Vec::new()
        }
    };
    chosen
        .into_iter()
        .map(|head| (Some(head.pr), head.owner_only))
        .collect()
}

/// One pass: the sweep first, so an item of an old head is cancelled before the scan files the same
/// failing test on the moved head, then the scan.
#[allow(clippy::too_many_arguments)]
pub(super) fn scan_and_sweep(
    gh: &mut impl Github,
    repo: &str,
    dir: &Path,
    flakes: &BTreeMap<String, String>,
    dry: bool,
    define: impl FnMut(&mut Task) -> Result<bool>,
    owner: impl FnMut(&mut Task) -> Result<bool>,
    cancel: impl FnMut(&str, Option<&str>) -> Result<keeper::Cancellation>,
) -> Result<Vec<String>> {
    let mut rows = sweep::sweep(gh, dir, dry, cancel)?;
    rows.extend(scan_with_owner(gh, repo, dir, flakes, dry, define, owner)?);
    Ok(rows)
}

/// The scan of a repository without landing trains' owner delivery.
#[cfg(test)]
pub(super) fn scan(
    gh: &mut impl Github,
    repo: &str,
    dir: &Path,
    flakes: &BTreeMap<String, String>,
    dry: bool,
    define: impl FnMut(&mut Task) -> Result<bool>,
) -> Result<Vec<String>> {
    scan_with_owner(gh, repo, dir, flakes, dry, define, |_| Ok(false))
}

/// `owner` hears the failures of landing trains (true when a recorded batch took it); `define` files
/// the fix items of main and records other live pull request failures locally.
fn scan_with_owner(
    gh: &mut impl Github,
    repo: &str,
    dir: &Path,
    flakes: &BTreeMap<String, String>,
    dry: bool,
    mut define: impl FnMut(&mut Task) -> Result<bool>,
    mut owner: impl FnMut(&mut Task) -> Result<bool>,
) -> Result<Vec<String>> {
    // Dry runs do not create even a lock file or directory.
    let _lock = if dry {
        None
    } else {
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        Some(atomic::lock(&dir.join("scan")).map_err(|e| e.to_string())?)
    };
    let task_path = dir.join("tasks.jsonl");
    let mut tasks = load_tasks(&task_path)?;
    let mut reruns: Reruns = read(&dir.join("reruns.json"))?;
    let prs = gh.pages("pulls?state=open&per_page=100", None)?;
    let mut heads = BTreeMap::new();
    for pr in prs {
        // A draft and a CI probe belong to their own writer; a landing train reaches only its recorded
        // owner. Neither gets a fix lane.
        let lane = sweep::lane(&pr);
        if lane == sweep::Lane::None {
            continue;
        }
        let sha = text(&pr["head"], "sha")?.to_owned();
        // One commit can head several pull requests (a train and an ordinary one): each keeps its entry.
        let branch = pr["head"]["ref"].as_str().unwrap_or_default().to_owned();
        let source = pr["head"]["repo"]["full_name"].as_str().map(str::to_owned);
        heads.entry(sha).or_insert_with(Vec::new).push(Head {
            pr: number(&pr, "number")?,
            owner_only: lane == sweep::Lane::Owner,
            branch,
            source,
        });
    }
    let workflow = "actions/workflows/tests.yml/runs?status=completed&per_page=100";
    // Only the newest completed run per head/event is used and GitHub lists
    // newest first, so one page per query bounds API use regardless of history.
    let mut runs = gh.page(&format!("{workflow}&branch=main"), Some("workflow_runs"))?;
    for sha in heads.keys() {
        runs.extend(gh.page(&format!("{workflow}&head_sha={sha}"), Some("workflow_runs"))?);
    }
    // GitHub returns newest first, but sorting also makes fixtures/order changes safe.
    runs.sort_by_key(|r| std::cmp::Reverse(r["id"].as_u64().unwrap_or(0)));
    let mut seen = BTreeSet::new();
    let (mut output, mut new_flake_lessons) = (Vec::new(), BTreeSet::new());
    let mut artifact_runs = BTreeMap::new();
    for run in runs {
        let sha = text(&run, "head_sha")?;
        let event = text(&run, "event")?;
        let targets = targets_of(&run, sha, event, &heads);
        if targets.is_empty() {
            continue;
        }
        let run_id = number(&run, "id")?;
        for (pr, owner_only) in targets {
            let head = match pr {
                Some(pr) => format!("pr-{pr}"),
                None => "main".to_owned(),
            };
            let selection = format!("{repo}/{head}/{event}");
            // Our rerun temporarily disappears from the completed-only response.
            // Never walk backwards into older failures while that attempt runs.
            let observed = (head.clone(), event.to_owned());
            if reruns.newest.get(&selection).is_some_and(|id| *id > run_id)
                || seen.contains(&observed)
            {
                continue;
            }
            match verified_non_test_run(
                run_id,
                run["run_attempt"].as_u64(),
                &run["event"],
                &run["display_title"],
                |endpoint| gh.value(endpoint),
            ) {
                Ok(true) => break,
                Ok(false) => {
                    seen.insert(observed);
                }
                Err(error) => {
                    // Hold this head's cursor without delaying checks for other refs.
                    seen.insert(observed);
                    output.push(format!(
                        "ci-watch unconfirmed run={run_id} head={head}: {error}"
                    ));
                    continue;
                }
            }
            if !dry && reruns.newest.get(&selection) != Some(&run_id) {
                reruns.newest.insert(selection, run_id);
                save(&dir.join("reruns.json"), &reruns)?;
            }
            if !failed(&run) {
                if !dry {
                    if let Err(error) = super::timing::observe(gh, repo, dir, &run) {
                        output.push(format!("ci-watch timing run={run_id}: {error}"));
                    }
                }
                continue;
            }
            let jobs = gh
                .pages(
                    &format!("actions/runs/{run_id}/jobs?filter=latest&per_page=100"),
                    Some("jobs"),
                )
                .unwrap_or_default();
            let corroborated = match artifact_runs.entry((run_id, run["run_attempt"].as_u64())) {
                std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert(flake_artifact::observe(
                        gh,
                        repo,
                        dir,
                        dry,
                        &run,
                        &mut output,
                        &mut new_flake_lessons,
                    )?)
                }
            };
            let mut failures = Vec::new();
            let mut classified = false;
            for job in jobs {
                if !failed(&job) {
                    continue;
                }
                let name = logs::scrub(text(&job, "name")?);
                let job_id = number(&job, "id")?;
                let log = gh.log(job_id).unwrap_or_else(|_| {
                    "Job log unavailable; inspect the failed job on GitHub".into()
                });
                for (test, excerpt) in logs::failures(&log) {
                    let test = logs::scrub(&test);
                    // The lesson owns this failure, but a train still needs its red-run notification.
                    if owner_only
                        || !corroborated
                            .get(&job_id)
                            .is_some_and(|ids| ids.contains(&test))
                    {
                        failures.push((name.clone(), test, excerpt));
                    } else {
                        classified = true;
                    }
                }
            }
            if failures.is_empty() && !classified {
                failures.push((
                    fix_key::WORKFLOW_JOB.into(),
                    fix_key::JOB_FAILURE.into(),
                    "No failing job logs available".into(),
                ));
            }
            let known: BTreeSet<_> = failures
                .iter()
                .filter_map(|(_, test, _)| flakes.get(test).cloned())
                .collect();
            let attempted =
                run["run_attempt"].as_u64().unwrap_or(1) > 1 || reruns.runs.contains(&run_id);
            let mut rerun_failed = false;
            if !known.is_empty() {
                let action = if attempted {
                    "recurrence"
                } else {
                    "rerun failed jobs"
                };
                let sighting = format!(
                    "{run_id}:{}:{action}",
                    run["run_attempt"].as_u64().unwrap_or(1)
                );
                let new_sighting = !reruns.sightings.contains(&sighting);
                if new_sighting {
                    output.push(format!(
                        "{action}: {head} run {run_id} {}",
                        known.iter().cloned().collect::<Vec<_>>().join(", ")
                    ));
                }
                if !dry {
                    // Reserve before requesting: a lost response must not cause another rerun.
                    if !attempted {
                        reruns.runs.insert(run_id);
                        save(&dir.join("reruns.json"), &reruns)?;
                        if gh.rerun(run_id).is_err() {
                            rerun_failed = true;
                            output.push(format!(
                                "rerun request failed: {head} run {run_id}; creating fix tasks"
                            ));
                        }
                    }
                    if new_sighting {
                        let line = serde_json::json!({"run_id":run_id,"head":head,"action":action,"keepers":known,"at":chrono::Utc::now().to_rfc3339()});
                        super::recurrence::record(dir, &line, None)?;
                        reruns.sightings.insert(sighting);
                        save(&dir.join("reruns.json"), &reruns)?;
                    }
                }
            }
            for (job, test, excerpt) in failures {
                if owner_only && !dry {
                    if let Some(pr) = pr {
                        let observations =
                            reruns.train_failures.entry(repo.to_owned()).or_default();
                        if super::train_reds::note(observations, pr, &test) {
                            save(&dir.join("reruns.json"), &reruns)?;
                        }
                    }
                }
                if !attempted && !rerun_failed && flakes.contains_key(&test) {
                    continue;
                }
                let key = if owner_only {
                    // The batch owner route does not create Keeper fix tasks.
                    fix_key::fix_key(repo, &head, &test)
                } else {
                    fix_key::observed_key(repo, &head, &job, &test, &tasks).0
                };
                if owner_only {
                    let mut task = Task {
                        key: key.clone(),
                        head: head.clone(),
                        pr,
                        run_id,
                        job,
                        test,
                        excerpt,
                        priority: 10,
                        keeper_defined: false,
                        keeper_key: None,
                        sha: Some(sha.to_owned()),
                        sightings: vec![],
                    };
                    if dry {
                        output.push(format!("would route train failure: {key}"));
                    } else {
                        match owner(&mut task) {
                            Ok(true) => {
                                output.push(format!("routed train failure to its batch: {key}"))
                            }
                            Ok(false) => {
                                output.push(format!("train failure has no recorded batch: {key}"))
                            }
                            Err(error) => output.push(format!(
                                "keeper delivery pending: {key}: {}",
                                logs::scrub(&error)
                            )),
                        }
                    }
                    continue;
                }
                // The sweep could not cancel the item of an older head (keeper down): keep that row, and
                // its keeper lane, for the next pass instead of reusing the lane for the new head. A row
                // that never stored its head counts as moved when it was filed by another run.
                if let Some(old) = tasks.get(&key) {
                    let moved = match &old.sha {
                        Some(then) => then != sha,
                        None => old.run_id != run_id,
                    };
                    if !dry && pr.is_some() && moved {
                        output.push(format!("cancel pending: {key}"));
                        continue;
                    }
                }
                let old = tasks.get(&key);
                let mut task = Task {
                    key: key.clone(),
                    head: head.clone(),
                    pr,
                    run_id,
                    job,
                    test,
                    excerpt,
                    priority: if pr.is_some() { 0 } else { 10 },
                    keeper_defined: old.is_some_and(|t| t.keeper_defined && t.run_id == run_id),
                    keeper_key: old.and_then(|t| t.keeper_key.clone()),
                    sha: Some(sha.to_owned()),
                    sightings: vec![],
                };
                fix_key::add_sighting(&mut task, old);
                output.push(fix_key::task_output(&task, old, dry)?);
                if !dry {
                    store_task(&task_path, &mut tasks, task, &mut define, &mut output)?;
                }
            }
        }
    }
    Ok(output)
}

/// Persists a fix task first, so a keeper outage never loses it, then defines it in the keeper.
pub(super) fn store_task(
    path: &Path,
    tasks: &mut BTreeMap<String, Task>,
    mut task: Task,
    define: &mut impl FnMut(&mut Task) -> Result<bool>,
    output: &mut Vec<String>,
) -> Result<bool> {
    let key = task.key.clone();
    tasks.insert(key.clone(), task.clone());
    update_tasks(path, |rows| rows.insert(key.clone(), task.clone()))?;
    let mut pending = false;
    if !task.keeper_defined {
        match define(&mut task) {
            Ok(defined) => task.keeper_defined = defined,
            Err(error) => {
                pending = true;
                output.push(format!(
                    "keeper delivery pending: {}: {}",
                    task.key,
                    logs::scrub(&error)
                ))
            }
        }
    }
    tasks.insert(key.clone(), task.clone());
    update_tasks(path, |rows| rows.insert(key, task))?;
    Ok(pending)
}
