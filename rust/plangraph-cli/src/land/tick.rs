//! Drive one train closing from a frozen READY selection.
use super::accept::{self, AcceptGate};
use super::cli;
use super::main_state::{Answer, State};
use super::own_replay::NativeBatches;
use super::tick_forge::{Forge, LandingForge, Pull};
use super::tick_recovery::Recovery;
use super::train::{Manifest, PartIn};
use super::{combine, git, main_gh};
use crate::ci_watch::github::{self, Gh};
use serde::{Deserialize, Serialize};
#[path = "tick_plan.rs"]
mod tick_plan;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use tick_plan::{finish_plan, save_plan, Plan};

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Accepted {
    pub part: PartIn,
    pub accepted_at: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Mode {
    Off,
    Shadow,
    Apply,
}

#[derive(Deserialize)]
struct Config {
    mode: Mode,
    computed_go_request: Option<PathBuf>,
    parts: PathBuf,
    accept_dir: PathBuf,
    single_seat: Option<String>,
    out: PathBuf,
    grant_digest: String,
    snapshot_position: u64,
    #[serde(default)]
    attributes: String,
    #[serde(default)]
    protected: Vec<String>,
}

/// Fill the remaining train places when three parts are ready or the oldest waited an hour.
pub(super) fn select(
    now: i64,
    accepted: &[Accepted],
    covered: &[PartIn],
    places: usize,
) -> Vec<PartIn> {
    let waiting: Vec<_> = accepted
        .iter()
        .filter(|entry| !covered.contains(&entry.part))
        .collect();
    if waiting.len() < 3
        && !waiting
            .iter()
            .any(|entry| now.saturating_sub(entry.accepted_at) >= 3600)
    {
        return Vec::new();
    }
    waiting
        .into_iter()
        .take(places)
        .map(|entry| entry.part.clone())
        .collect()
}

/// Use the same repository-specific main observation as manual builds.
pub(super) fn run(home: &Path, flags: &BTreeMap<String, String>) -> Result<Vec<String>, String> {
    run_mode(home, flags, false)
}

/// Cut beta from the counted selection without opening a CI pull request.
pub(super) fn promote_beta(
    home: &Path,
    flags: &BTreeMap<String, String>,
) -> Result<Vec<String>, String> {
    run_mode(home, flags, true)
}

/// Read the native writer ranges and the live main observation before taking a train slot.
fn run_mode(
    home: &Path,
    flags: &BTreeMap<String, String>,
    beta_only: bool,
) -> Result<Vec<String>, String> {
    let need = |flag: &str| {
        flags
            .get(flag)
            .ok_or_else(|| format!("usage: tick requires --{flag}"))
    };
    let config: Config = cli::read(need("config")?)?;
    if matches!(config.mode, Mode::Off) {
        return Ok(vec![r#"{"tick":"off"}"#.into()]);
    }
    let repo = Path::new(need("repo")?);
    let origin = git::out(repo, &["remote", "get-url", "origin"])?;
    let slug = github::repository(&origin)?;
    let dir = git::out(
        repo,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    let state = Path::new(&dir).join("plangraph");
    std::fs::create_dir_all(&state).map_err(|e| e.to_string())?;
    let journal = state.join("train-tick.json");
    let _lock = crate::atomic::try_lock(&journal).map_err(|e| format!("tick: lock: {e}"))?;
    if matches!(config.mode, Mode::Apply) {
        let sync = super::alpha::sync_main(repo)?;
        if let Some(sync) = sync.filter(|row| row.state == "conflict") {
            return Ok(vec![
                serde_json::json!({"tick":"wait","reason":"alpha_main_conflict","alpha_sync":sync})
                    .to_string(),
            ]);
        }
    }
    if let Some(request) = config.computed_go_request.as_deref().filter(|_| !beta_only) {
        if let Some(row) =
            super::go_land::run(home, repo, request, matches!(config.mode, Mode::Apply))?
        {
            return Ok(vec![row]);
        }
    }
    let (repo_id, ledger) = main_gh::repo_and_ledger(home, Some(&slug), "main")?;
    let matrix = main_gh::matrix_from_toml(main_gh::MATRIX)?;
    let main = main_gh::answer_for(repo_id, "main", ledger, &matrix);
    let mut forge = Forge {
        gh: Gh { repo: slug },
        check_home: home.into(),
    };
    let batches = super::own_replay::native_batches(home, repo)?;
    tick_mode(
        repo, &config, &journal, &main, &mut forge, &batches, beta_only,
    )
}

/// Drive one locked tick, reporting refusals and retaining interrupted forge work for retry.
#[cfg(test)]
fn tick(
    repo: &Path,
    config: &Config,
    journal: &Path,
    main: &Answer,
    forge: &mut impl LandingForge,
) -> Result<Vec<String>, String> {
    tick_mode(
        repo,
        config,
        journal,
        main,
        forge,
        &Default::default(),
        false,
    )
}

/// Replay counted native ranges without consuming a CI slot when only updating beta.
fn tick_mode(
    repo: &Path,
    config: &Config,
    journal: &Path,
    main: &Answer,
    forge: &mut impl LandingForge,
    batches: &NativeBatches,
    beta_only: bool,
) -> Result<Vec<String>, String> {
    if main.state != State::Green {
        return Ok(vec![
            serde_json::json!({"tick":"wait","main":main.tip,"reason":main.state}).to_string(),
        ]);
    }
    let accept = AcceptGate::configured(config.accept_dir.clone(), config.single_seat.as_deref())?
        .with_native_batches(batches);
    let saved = if beta_only {
        None
    } else {
        match std::fs::read(journal) {
            Ok(bytes) => Some(
                serde_json::from_slice::<Plan>(&bytes)
                    .map_err(|e| format!("tick: journal: {e}"))?,
            ),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(format!("tick: journal: {e}")),
        }
    };
    let (plan, sources) = if let Some(plan) = saved {
        if matches!(config.mode, Mode::Apply) {
            if let Some(result) =
                tick_plan::cancel_stale_recovery_base(journal, &plan, &main.tip, forge)?
            {
                return Ok(result);
            }
        }
        let sources = manifests(&config.out, &plan.sources)?;
        (plan, sources)
    } else {
        let pace_path = journal.with_file_name("train-pace.json");
        let mut pace = super::train_pace::Pace::read(&pace_path)?;
        let mut all_pulls = forge.open_trains()?;
        all_pulls.retain(|pull| !pace.recovered(&pull.head));
        let sources = manifests(&config.out, &all_pulls)?;
        if !beta_only && matches!(config.mode, Mode::Apply) {
            for (pull, manifest) in all_pulls.iter().zip(&sources) {
                if let Some((recovery, remaining)) =
                    forge.red_recovery(repo, pull, manifest, &config.protected)?
                {
                    let mut plan = Plan::new(&main.tip, remaining, vec![pull.clone()], None)?;
                    plan.recovery = Some(recovery);
                    save_plan(journal, &plan)?;
                    return finish_plan(
                        repo,
                        config,
                        journal,
                        main,
                        forge,
                        accept,
                        plan,
                        &[],
                        false,
                    );
                }
            }
            if !all_pulls.is_empty() {
                for pull in &all_pulls {
                    if forge.train_green(pull)? {
                        pace.record(&pull.head, true);
                        pace.review_parked(&pull.head, forge.delta_accepted(&pull.head)?, main.at);
                    }
                }
                pace.save(&pace_path)?;
            }
        }
        let pulls: Vec<_> = all_pulls
            .iter()
            .filter(|pull| !pace.parked(&pull.head, main.at))
            .collect();
        let mut ready: Vec<Accepted> = cli::read(&config.parts.to_string_lossy())?;
        let observed: std::collections::BTreeSet<_> = ready.iter().map(|row| row.part.pr).collect();
        ready.extend(
            forge
                .writer_checked_parts(&batches.accepted)?
                .into_iter()
                .filter(|row| !observed.contains(&row.part.pr)),
        );
        let mut parts = combine::source_parts(&sources)?;
        let mut accepted = Vec::new();
        for entry in ready {
            if entry.accepted_at <= 0
                || entry.accepted_at > main.at
                || !super::chain::full_sha(&entry.part.head)
            {
                return Err(format!(
                    "tick: invalid READY head or acceptance time for #{}",
                    entry.part.pr
                ));
            }
            if !pace.part_is_parked(&entry.part.head)
                && !git::is_ancestor(repo, &entry.part.head, &main.tip)?
            {
                accepted.push(entry);
            }
        }
        let (native, mut accepted) = batches.admitted(accepted, beta_only, |row| &mut row.part);
        if native {
            if !beta_only && pulls.len() >= 2 {
                return Ok(vec![
                    r#"{"tick":"wait","reason":"two_trains_active"}"#.into()
                ]);
            }
            let eligible = accepted
                .iter()
                .map(|row| row.part.clone())
                .collect::<Vec<_>>();
            let promotion = beta_only.then(|| accept.for_promotion());
            let counted = accept::counted_parts(promotion.as_ref().unwrap_or(&accept), &eligible)?;
            accepted.retain(|row| {
                row.part.own_base.is_some()
                    && counted.contains(&row.part.pr)
                    && !parts.contains(&row.part)
            });
            accepted.sort_by_key(|row| (row.accepted_at, row.part.pr));
            if accepted.is_empty()
                || !beta_only && select(main.at, &accepted, &[], pace.cap()).is_empty()
            {
                return Ok(vec![
                    r#"{"tick":"wait","reason":"closing_threshold"}"#.into()
                ]);
            }
            let cap = pace.cap();
            let plan = Plan::new(
                &main.tip,
                accepted.into_iter().map(|row| row.part).collect(),
                Vec::new(),
                Some(cap),
            )?;
            (plan, Vec::new())
        } else {
            for row in &accepted {
                row.part.check_receipt()?;
            }
            if parts.len() > pace.cap() {
                return Ok(vec![
                    serde_json::json!({"tick":"wait","reason":"train_capacity","cap":pace.cap()})
                        .to_string(),
                ]);
            }
            let waiting = select(main.at, &accepted, &parts, pace.cap() - parts.len());
            if waiting.is_empty() && all_pulls.len() < 2 {
                return Ok(vec![
                    serde_json::json!({"tick":"wait","main":main.tip,"reason":"closing_threshold"})
                        .to_string(),
                ]);
            }
            parts.extend(waiting);
            (Plan::new(&main.tip, parts, all_pulls, None)?, sources)
        }
    };
    finish_plan(
        repo, config, journal, main, forge, accept, plan, &sources, beta_only,
    )
}

/// Locate each source's stored manifest and bind it to the open head before using its parts.
fn manifests(out: &Path, pulls: &[Pull]) -> Result<Vec<Manifest>, String> {
    pulls
        .iter()
        .map(|pull| {
            let name = pull
                .branch
                .strip_prefix("land/train-")
                .filter(|s| {
                    !s.is_empty()
                        && s.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
                })
                .ok_or_else(|| format!("tick: unsupported train branch {}", pull.branch))?;
            let path = out.join(format!("{name}.manifest.json"));
            let manifest: Manifest = cli::read(&path.to_string_lossy())?;
            if manifest.build != name || manifest.train_sha != pull.head {
                return Err(format!(
                    "tick: manifest does not bind source #{} at {}",
                    pull.number, pull.head
                ));
            }
            Ok(manifest)
        })
        .collect()
}

#[cfg(test)]
#[path = "tick_tests.rs"]
mod tests;
