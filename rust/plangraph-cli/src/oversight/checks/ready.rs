use super::{Context, Observation};
use crate::ci_watch::github::{repository, same_head_repository, Gh, Github};
use crate::land::{
    accept::{self, AcceptGate},
    git, reseat, review_retry,
    waiting::{Status, Waiting},
};
use crate::oversight::{
    finding::{Severity, Signal},
    inbox::{entries, read_json},
};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

pub(in crate::oversight) const ID: &str = "pr.ready";

#[derive(Default)]
struct Receipt {
    at: i64,
    runs: BTreeSet<String>,
    recheck: Option<reseat::Owner>,
}

/// Surface overdue accepted heads in the same inbox used by the landing owner.
pub(super) fn evaluate(ctx: &Context<'_>) -> Result<Observation, String> {
    let accept_dir = ctx.env.get("PG_LAND_ACCEPT_DIR").map(Path::new);
    let single = ctx.env.get("PG_LAND_SINGLE_SEAT").map(String::as_str);
    let mut rows = observe(ctx.home, Path::new("."), ctx.now, accept_dir, single)?;
    let mut requests = BTreeMap::new();
    let mut queue_error = None;
    if let Some(dir) = accept_dir {
        let gate = AcceptGate::new(
            dir.to_owned(),
            single.unwrap_or(accept::DEFAULT_SINGLE_SEAT),
        );
        let state = ctx.home.join(".local/state/plangraph");
        let repository = if rows
            .iter()
            .any(|row| matches!(row.status, Status::ReviewUncounted) && row.recheck.is_none())
        {
            let origin = git::out(Path::new("."), &["remote", "get-url", "origin"])?;
            Some(repository(&origin)?)
        } else {
            None
        };
        for row in &mut rows {
            if !matches!(row.status, Status::ReviewUncounted) {
                continue;
            }
            row.recheck_state = Some(match row.recheck.as_ref() {
                Some(owner) => match reseat::queue(&state, owner, &gate.policy_key(), ctx.now) {
                    Ok(()) => "seat requeued".into(),
                    Err(error) => format!("seat queue pending: {error}"),
                },
                None => match review_retry::enqueue(
                    ctx.home,
                    repository
                        .as_deref()
                        .ok_or("review queue repository unavailable")?,
                    &gate,
                    row,
                    ctx.now,
                ) {
                    Ok(path) => {
                        requests.insert(row.head.clone(), path);
                        "seat request queued for dispatch".into()
                    }
                    Err(error) => {
                        let reason = format!("seat queue pending: {error}");
                        queue_error = Some(error);
                        reason
                    }
                },
            });
        }
    }
    let signals = rows
        .iter()
        .filter(|row| row.alarm())
        .map(|row| {
            let mut signal = Signal::new(&row.head, Severity::Warn, &row.line());
            signal.window_count = Some(1);
            signal.evidence = json!(row);
            if let Some(path) = requests.get(&row.head) {
                signal.evidence["review_request"] = json!(path);
            }
            signal
        })
        .collect();
    Ok(Observation {
        signals,
        complete: queue_error.is_none(),
        blind: queue_error,
        data: json!(rows),
    })
}

/// Read current forge and repository observations for the same projection as the digest.
pub(crate) fn observe(
    home: &Path,
    repo: &Path,
    now: i64,
    accept_dir: Option<&Path>,
    single: Option<&str>,
) -> Result<Vec<Waiting>, String> {
    let slug = repository(&git::out(repo, &["remote", "get-url", "origin"])?)?;
    let mut gh = Gh { repo: slug.clone() };
    let pulls = gh.pages("pulls?state=open&per_page=100", None)?;
    let mut receipts = receipts(&home.join(".local/state/plangraph/runs"), &slug, &pulls)?;
    for pull in &pulls {
        if train_pr(pull, &slug) {
            let head = pull_head(pull)?;
            if let Some(at) = crate::land::delta::accepted_at(home, head)? {
                add_receipt(&mut receipts, head, at, &[]);
            }
        }
    }
    let uncounted = accept_dir
        .map(|dir| {
            let gate = AcceptGate::new(
                dir.to_owned(),
                single.unwrap_or(accept::DEFAULT_SINGLE_SEAT),
            );
            accept::uncounted_heads(
                &gate,
                receipts
                    .iter()
                    .map(|(head, row)| (head.clone(), row.runs.iter().cloned().collect())),
            )
        })
        .transpose()?
        .unwrap_or_default();
    let frozen = crate::land::delivery::heads(repo)?;
    project(
        repo,
        &slug,
        &mut gh,
        pulls,
        Projection {
            receipts,
            uncounted: &uncounted,
            frozen: &frozen,
        },
        now,
    )
}

struct Projection<'a> {
    receipts: BTreeMap<String, Receipt>,
    uncounted: &'a BTreeSet<String>,
    frozen: &'a BTreeMap<String, Vec<String>>,
}

/// Find open PRs and trains at pinned heads, including heads with a receipt but no PR.
fn project(
    repo: &Path,
    slug: &str,
    gh: &mut impl Github,
    pulls: Vec<Value>,
    inputs: Projection<'_>,
    now: i64,
) -> Result<Vec<Waiting>, String> {
    let Projection {
        receipts,
        uncounted,
        frozen,
    } = inputs;
    if receipts.is_empty() {
        return Ok(Vec::new());
    }
    let main = gh.value("branches/main")?;
    let main = sha(&main["commit"]["sha"]).ok_or("main's head is unavailable")?;
    let trains: Vec<_> = pulls.iter().filter(|pr| train_pr(pr, slug)).collect();
    let mut delivered = BTreeSet::new();
    for (train, heads) in frozen {
        if heads.iter().any(|head| receipts.contains_key(head))
            && contains(repo, gh, train, main, true)? == Some(true)
        {
            delivered.extend(heads.iter().map(String::as_str));
        }
    }
    let mut required = None;
    let mut rows = Vec::new();
    for (head, receipt) in receipts {
        if delivered.contains(head.as_str()) {
            continue;
        }
        let pull = pulls.iter().find(|pr| pr["head"]["sha"] == head.as_str());
        if contains(repo, gh, &head, main, pull.is_some())? == Some(true) {
            continue;
        }
        let mut in_train = None;
        for train in &trains {
            let train_head = pull_head(train)?;
            if frozen
                .get(train_head)
                .is_some_and(|heads| heads.contains(&head))
                || contains(repo, gh, &head, train_head, pull.is_some())? == Some(true)
            {
                in_train = Some(number(train)?);
                break;
            }
        }
        let status = if let Some(pr) = in_train {
            Status::InTrain(pr)
        } else if uncounted.contains(&head) {
            Status::ReviewUncounted
        } else if let Some(pr) = pull {
            pull_status(repo, gh, pr, &head, &mut required)?
        } else {
            Status::NoPullRequest
        };
        let mut waiting = Waiting::new(head, receipt.at, now, status);
        waiting.recheck = receipt.recheck;
        rows.push(waiting);
    }
    rows.sort_by(|left, right| {
        right
            .age_seconds
            .cmp(&left.age_seconds)
            .then(left.head.cmp(&right.head))
    });
    Ok(rows)
}

/// Confirm a PR's live head before using its draft, mergeability and required gate facts.
fn pull_status(
    repo: &Path,
    gh: &mut impl Github,
    pr: &Value,
    head: &str,
    required: &mut Option<Required>,
) -> Result<Status, String> {
    let id = number(pr)?;
    if pr["draft"] == true {
        return Ok(Status::Draft(id));
    }
    let detail = gh.value(&format!("pulls/{id}"))?;
    if detail["state"] != "open" || detail["head"]["sha"] != head {
        return Ok(Status::Pending(id));
    }
    if detail["draft"] == true {
        return Ok(Status::Draft(id));
    }
    if detail["mergeable"] == false {
        let files = sha(&detail["base"]["sha"])
            .map(|base| conflict_paths(repo, base, head))
            .unwrap_or_default();
        return Ok(Status::Conflict(id, files));
    }
    if required.is_none() {
        *required = Some(required_checks(gh)?);
    }
    match gates(gh, head, required.as_deref().unwrap_or(&[]))? {
        Gate::Red(name) => Ok(Status::Red(id, name)),
        Gate::Green if detail["mergeable"] == true => Ok(Status::Ready(id)),
        _ => Ok(Status::Pending(id)),
    }
}

/// Ask Git for just the conflict paths of the two observed commits, without touching the checkout.
fn conflict_paths(repo: &Path, base: &str, head: &str) -> Vec<String> {
    let Ok(result) = git::run(
        repo,
        None,
        &[
            "merge-tree",
            "--write-tree",
            "--name-only",
            "--no-messages",
            "-z",
            base,
            head,
        ],
    ) else {
        return Vec::new();
    };
    if result.status.code() != Some(1) {
        return Vec::new();
    }
    result
        .stdout
        .split(|&byte| byte == 0)
        .skip(1)
        .filter(|path| !path.is_empty())
        .map(|path| String::from_utf8_lossy(path).into_owned())
        .collect()
}

/// Read ancestry from local objects when possible, then use the forge for missing objects.
fn contains(
    repo: &Path,
    gh: &mut impl Github,
    head: &str,
    tip: &str,
    visible: bool,
) -> Result<Option<bool>, String> {
    if head == tip {
        return Ok(Some(true));
    }
    if let Ok(result) = git::is_ancestor(repo, head, tip) {
        return Ok(Some(result));
    }
    // A local accepted head may never have been pushed.
    if !visible {
        return Ok(None);
    }
    let Ok(value) = gh.value(&format!("compare/{head}...{tip}")) else {
        return Ok(None);
    };
    match value["status"].as_str() {
        Some("ahead" | "identical") => Ok(Some(true)),
        Some("behind" | "diverged") => Ok(Some(false)),
        _ => Err("accepted-head listing: forge comparison returned no ancestry status".into()),
    }
}

/// Accept only a complete object ID from the forge or the journal.
fn sha(value: &Value) -> Option<&str> {
    value
        .as_str()
        .filter(|head| head.len() == 40 && head.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

/// Read the forge identity needed for a PR detail lookup.
fn number(pr: &Value) -> Result<u64, String> {
    pr["number"]
        .as_u64()
        .ok_or_else(|| "pull missing number".into())
}

/// Bind observations to the exact forge head.
fn pull_head(pr: &Value) -> Result<&str, String> {
    sha(&pr["head"]["sha"]).ok_or_else(|| "pull missing head".into())
}

/// Only an open main-bound train from this repository can cover a head.
fn train_pr(pr: &Value, slug: &str) -> bool {
    pr["base"]["ref"] == "main"
        && same_head_repository(pr, slug)
        && pr["head"]["ref"]
            .as_str()
            .is_some_and(|branch| branch.starts_with("land/train-"))
}

/// Load exact native ACCEPT receipts scoped by a visible PR or the originating checkout's origin.
fn receipts(root: &Path, slug: &str, pulls: &[Value]) -> Result<BTreeMap<String, Receipt>, String> {
    if !root.is_dir() {
        return Err("acceptance record directory unavailable".into());
    }
    let known: BTreeSet<_> = pulls.iter().map(pull_head).collect::<Result<_, _>>()?;
    let mut repos = BTreeMap::<PathBuf, bool>::new();
    let mut accepted = BTreeMap::new();
    for dir in entries(root, true)? {
        let Some(row) = read_json::<Value>(&dir.join("record.json"))? else {
            continue;
        };
        for review in row["reviews"].as_array().into_iter().flatten() {
            let receipt = &review["head_acceptance"];
            let Some(head) = sha(&receipt["head"]) else {
                continue;
            };
            if review["verdict"] != "ACCEPT" || receipt["head"] != review["head"] {
                continue;
            }
            let Some(runs) = receipt["seat_runs"]
                .as_array()
                .filter(|runs| !runs.is_empty())
            else {
                continue;
            };
            if !known.contains(head)
                && !row["repo"].as_str().is_some_and(|path| {
                    path.eq_ignore_ascii_case(slug)
                        || *repos.entry(path.into()).or_insert_with(|| {
                            git::out(Path::new(path), &["remote", "get-url", "origin"])
                                .and_then(|origin| repository(&origin))
                                .is_ok_and(|name| name.eq_ignore_ascii_case(slug))
                        })
                })
            {
                continue;
            }
            let at = receipt["accepted_at"]
                .as_f64()
                .ok_or("acceptance receipt missing timestamp")? as i64;
            add_receipt(&mut accepted, head, at, runs);
            if let Some(owner) = reseat::Owner::from_record(&row, head) {
                accepted.get_mut(head).expect("receipt inserted").recheck = Some(owner);
            }
        }
    }
    Ok(accepted)
}

/// Keep the first acceptance time while collecting every seat receipt for the same exact head.
fn add_receipt(result: &mut BTreeMap<String, Receipt>, head: &str, at: i64, runs: &[Value]) {
    let row = result.entry(head.to_owned()).or_insert_with(|| Receipt {
        at,
        ..Receipt::default()
    });
    row.at = row.at.min(at);
    row.runs
        .extend(runs.iter().filter_map(Value::as_str).map(str::to_owned));
}

#[path = "ready_gate.rs"]
mod gate;
pub(crate) use gate::release_gate;
use gate::{gates, required_checks, Gate, Required};

#[cfg(test)]
#[path = "ready_tests.rs"]
mod tests;
