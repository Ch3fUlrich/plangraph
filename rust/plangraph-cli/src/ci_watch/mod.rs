//! One bounded CI scan; all external effects are behind the Github adapter.
#[cfg(test)]
mod batch_delivery_tests;
pub mod batch_failure;
#[cfg(test)]
mod batch_failure_tests;
mod fix_key;
#[cfg(test)]
mod fix_key_tests;
mod flake_artifact;
pub(crate) mod github;
pub(crate) mod keeper;
#[cfg(test)]
mod ledger_tests;
pub(crate) mod logs;
pub mod main_freeze;
pub mod main_freeze_gh;
#[cfg(test)]
mod main_freeze_gh_tests;
#[cfg(test)]
mod main_freeze_tests;
pub(crate) mod open_heads;
mod recurrence;
mod scan;
mod sweep;
#[cfg(test)]
mod sweep_keeper_tests;
#[cfg(test)]
mod sweep_match_tests;
#[cfg(test)]
mod sweep_tests;
#[cfg(test)]
mod tests;
mod timing;
pub(crate) mod train_reds;

use crate::atomic;
use github::{Gh, Github};
#[cfg(test)]
use scan::scan;
use scan::scan_and_sweep;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

type Result<T> = std::result::Result<T, String>;
/// One failing run that matched an existing fix task.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Sighting {
    pub run_id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Task {
    pub key: String,
    pub head: String,
    pub pr: Option<u64>,
    pub run_id: u64,
    pub job: String,
    pub test: String,
    pub excerpt: String,
    pub priority: u8,
    #[serde(default)]
    pub keeper_defined: bool,
    #[serde(default)]
    pub keeper_key: Option<String>,
    /// The head commit of the failing run; the sweep cancels the item once the pull request moves on.
    #[serde(default)]
    pub sha: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sightings: Vec<Sighting>,
}
#[derive(Deserialize)]
struct Flakes {
    flakes: BTreeMap<String, String>,
}
#[derive(Default, Deserialize, Serialize)]
struct Reruns {
    runs: BTreeSet<u64>,
    #[serde(default)]
    sightings: BTreeSet<String>,
    #[serde(default)]
    newest: BTreeMap<String, u64>,
    #[serde(default)]
    train_failures: BTreeMap<String, train_reds::RepoFailures>,
}

/// Read named recent and recurring train failures for replay in the joined checkout.
pub(crate) fn train_regressions(home: &Path, repo: &str) -> Result<BTreeSet<String>> {
    let rows: Reruns = read(&home.join(".local/state/plangraph/ci-watch/reruns.json"))?;
    Ok(rows
        .train_failures
        .get(repo)
        .map_or_else(BTreeSet::new, train_reds::selected))
}

fn read<T: serde::de::DeserializeOwned + Default>(path: &Path) -> Result<T> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| "invalid ci-watch state".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(_) => Err("cannot read ci-watch state".into()),
    }
}
fn save(path: &Path, value: &impl Serialize) -> Result<()> {
    atomic::write(path, &serde_json::to_vec(value).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())
}
fn save_tasks(path: &Path, tasks: &BTreeMap<String, Task>) -> Result<()> {
    let mut bytes = Vec::new();
    for task in tasks.values() {
        serde_json::to_writer(&mut bytes, task).map_err(|e| e.to_string())?;
        bytes.push(b'\n');
    }
    atomic::write(path, &bytes).map_err(|e| e.to_string())
}
fn load_tasks(path: &Path) -> Result<BTreeMap<String, Task>> {
    let mut tasks = BTreeMap::<String, Task>::new();
    match fs::read_to_string(path) {
        Ok(raw) => {
            for line in raw.lines() {
                let task: Task = serde_json::from_str(line).map_err(|_| "invalid task state")?;
                tasks.insert(task.key.clone(), task);
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
        Err(_) => return Err("cannot read tasks".into()),
    }
    Ok(tasks)
}
/// Persists a fix task first, so a keeper outage never loses it, then defines it in the keeper.
fn store_task(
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

/// Read-modify-write of the task ledger under its own lock. The scan, the sweep, the main-freeze handler
/// and the keeper checkpoint each hold a different pass lock, so every change to `tasks.jsonl` goes through
/// here and none writes back a copy it read before another changed the file.
fn update_tasks<T>(
    path: &Path,
    change: impl FnOnce(&mut BTreeMap<String, Task>) -> T,
) -> Result<T> {
    let _lock = atomic::lock(path).map_err(|e| e.to_string())?;
    let mut tasks = load_tasks(path)?;
    let out = change(&mut tasks);
    save_tasks(path, &tasks)?;
    Ok(out)
}
fn number(value: &Value, field: &str) -> Result<u64> {
    value[field]
        .as_u64()
        .ok_or_else(|| format!("missing GitHub {field}"))
}
fn text<'a>(value: &'a Value, field: &str) -> Result<&'a str> {
    value[field]
        .as_str()
        .ok_or_else(|| format!("missing GitHub {field}"))
}

pub(crate) fn failed(value: &Value) -> bool {
    matches!(
        value["conclusion"].as_str(),
        Some("failure" | "timed_out" | "startup_failure")
    )
}

pub fn run(home: &Path, env: &BTreeMap<String, String>, args: &[String]) -> Result<()> {
    if let [flag, rest @ ..] = args {
        if flag == "--junit-summary" {
            return timing::publish(rest);
        }
    }
    if args.iter().any(|a| {
        !matches!(a.as_str(), "--dry-run" | "--keeper" | "--main-freeze")
            && !a.starts_with("--ack=")
    }) {
        return Err(
            "usage: plangraph ci-watch [--dry-run] [--keeper] [--main-freeze] [--ack=ID]".into(),
        );
    }
    let dry = args.iter().any(|a| a == "--dry-run");
    let use_keeper = args.iter().any(|a| a == "--keeper");
    let remote = github::command("git", &["remote", "get-url", "origin"])?;
    let repo = github::repository(&remote)?;
    let root = github::command("git", &["rev-parse", "--show-toplevel"])?;
    let mapping = fs::read_to_string(Path::new(root.trim()).join("deploy/ci-watch/flakes.toml"))
        .map_err(|_| "cannot read deploy/ci-watch/flakes.toml")?;
    let flakes: Flakes = toml::from_str(&mapping).map_err(|_| "invalid flake mapping")?;
    let dir = home.join(".local/state/plangraph/ci-watch");
    let keeper_define = |task: &mut Task| {
        if use_keeper {
            keeper::define(env, task, &dir.join("tasks.jsonl"))
        } else {
            Ok(false)
        }
    };
    if let Some(id) = args.iter().find_map(|a| a.strip_prefix("--ack=")) {
        return main_freeze_gh::update_failures(&dir, |records| {
            if batch_failure::acknowledge(records, id) {
                Ok(())
            } else {
                Err("unknown failure record".into())
            }
        });
    }
    let now = chrono::Utc::now().timestamp();
    let mut rows = watch_scan(
        &mut Gh { repo: repo.clone() },
        &repo,
        &dir,
        &flakes.flakes,
        dry,
        |task| {
            // A failing head of a batch with a recorded owner goes to that batch's writer, not to a fix lane.
            if dry {
                return keeper_define(task);
            }
            route_or_define(&dir, task, now, keeper_define)
        },
        |task| main_freeze_gh::route_owned(&dir, task, now),
        |key, reason| cancel_item(use_keeper, env, key, reason),
        |flake| {
            if use_keeper {
                keeper::define_flake(env, flake)?;
            }
            Ok(use_keeper)
        },
    )?;
    if args.iter().any(|a| a == "--main-freeze") && !dry {
        rows.extend(run_main_freeze(
            &repo,
            &dir,
            &flakes.flakes,
            now,
            keeper_define,
            |key: &str| {
                if use_keeper {
                    sweep::close_main(&dir, key, |keeper_key, reason| {
                        keeper::cancel_for(env, keeper_key, reason)
                    })
                } else {
                    Ok(true)
                }
            },
        )?);
    }
    let pending = rows
        .iter()
        .any(|row| row.starts_with("keeper delivery pending:"));
    for row in rows {
        println!("{row}");
    }
    if pending {
        return Err("keeper delivery incomplete; local tasks retained".into());
    }
    Ok(())
}

/// Runs the scan and drains the durable flake deliveries through the selected Keeper adapter.
#[allow(clippy::too_many_arguments)]
fn watch_scan(
    gh: &mut impl Github,
    repo: &str,
    dir: &Path,
    flakes: &BTreeMap<String, String>,
    dry: bool,
    define: impl FnMut(&mut Task) -> Result<bool>,
    owner: impl FnMut(&mut Task) -> Result<bool>,
    cancel: impl FnMut(&str, Option<&str>) -> Result<keeper::Cancellation>,
    deliver_flake: impl FnMut(&flake_artifact::Evidence) -> Result<bool>,
) -> Result<Vec<String>> {
    let mut rows = scan_and_sweep(gh, repo, dir, flakes, dry, define, owner, cancel)?;
    if !dry {
        rows.extend(flake_artifact::deliver(dir, repo, deliver_flake)?);
    }
    Ok(rows)
}

/// Route owned batch failures, keep other PR failures local, and file main failures in keeper.
fn route_or_define(
    dir: &Path,
    task: &mut Task,
    now: i64,
    keeper: impl FnOnce(&mut Task) -> Result<bool>,
) -> Result<bool> {
    // The record is open and addressed to the batch: no unassigned fix lane is created.
    if main_freeze_gh::route_owned(dir, task, now)? {
        return Ok(true);
    }
    if task.pr.is_some() || task.head != "main" {
        return Ok(false);
    }
    keeper(task)
}

/// Cancels a keeper item. Without `--keeper` nothing is closed there, so the call fails and the sweep
/// keeps its local row until a run with the keeper can cancel the item.
fn cancel_item(
    use_keeper: bool,
    env: &BTreeMap<String, String>,
    key: &str,
    reason: Option<&str>,
) -> Result<keeper::Cancellation> {
    if use_keeper {
        keeper::cancel_for(env, key, reason)
    } else {
        Err("run with --keeper to cancel the keeper item".into())
    }
}

fn run_main_freeze(
    repo: &str,
    dir: &Path,
    flakes: &BTreeMap<String, String>,
    now: i64,
    define: impl FnMut(&mut Task) -> Result<bool>,
    close: impl FnMut(&str) -> Result<bool>,
) -> Result<Vec<String>> {
    use crate::land::main_gh::{matrix_from_toml, FileLedger, GhSource, MATRIX};
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let compare = repo.to_owned();
    let mut ledger = FileLedger {
        path: dir.join("main-tips.json"),
        descends: move |old: &str, new: &str| {
            Gh {
                repo: compare.clone(),
            }
            .value(&format!("compare/{old}...{new}"))
            .map(|v| matches!(v["status"].as_str(), Some("ahead" | "identical")))
            .unwrap_or(false)
        },
    };
    let mut source = GhSource {
        gh: Gh {
            repo: repo.to_owned(),
        },
        branch: "main".into(),
        now: || chrono::Utc::now().timestamp(),
        land_app: crate::land::main_gh::land_app_from_env(),
    };
    let answer =
        crate::land::main_state::observe(&mut source, &mut ledger, &matrix_from_toml(MATRIX)?);
    let mut gh = Gh {
        repo: repo.to_owned(),
    };
    let mut fx = main_freeze_gh::GhEffects {
        gh: &mut gh,
        repo: repo.to_owned(),
        dir,
        define,
        close,
    };
    main_freeze_gh::pass(dir, &answer, flakes, &mut fx, now)
}
