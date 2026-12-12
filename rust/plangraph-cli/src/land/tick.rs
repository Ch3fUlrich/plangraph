//! Drive one train closing from a frozen READY selection.
use super::accept::{self, AcceptGate};
use super::cli::{self, Build};
use super::main_state::{Answer, State};
use super::tick_forge::{Forge, LandingForge, Pull};
use super::train::{BuildOpen, Manifest, PartIn};
use super::{combine, git, main_gh};
use crate::ci_watch::github::{self, Gh};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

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

#[derive(Serialize, Deserialize)]
struct Plan {
    base: String,
    name: String,
    parts: Vec<PartIn>,
    sources: Vec<Pull>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cap: Option<usize>,
}

impl Plan {
    /// Address this frozen selection by its base, parts and source PRs for retry.
    fn new(
        base: &str,
        parts: Vec<PartIn>,
        sources: Vec<Pull>,
        cap: Option<usize>,
    ) -> Result<Self, String> {
        let bytes = if let Some(cap) = cap {
            serde_json::to_vec(&(base, &parts, &sources, cap))
        } else {
            serde_json::to_vec(&(base, &parts, &sources))
        }
        .map_err(|e| e.to_string())?;
        let name = format!("tick-{:x}", Sha256::digest(bytes));
        Ok(Self {
            base: base.into(),
            name,
            parts,
            sources,
            cap,
        })
    }

    /// Return the standard branch of the selected train.
    fn branch(&self) -> String {
        format!("land/train-{}", self.name)
    }

    /// Build once or verify the already published local candidate before resuming.
    fn build(
        &self,
        b: &Build,
        main: &Answer,
        sources: &[Manifest],
    ) -> Result<Option<Manifest>, String> {
        let read_manifest = || {
            cli::read::<Manifest>(
                &b.out
                    .join(format!("{}.manifest.json", b.name))
                    .to_string_lossy(),
            )
        };
        let reference = format!("refs/heads/{}", b.branch);
        if git::require_absent_ref(&b.repo, &reference).is_ok() {
            if self.cap.is_some() {
                cli::build_train(b, &main.state, &main.tip)?;
                if git::require_absent_ref(&b.repo, &reference).is_ok() {
                    return Ok(None);
                }
            } else {
                cli::build_scheduled_train(b, &main.state, &main.tip, sources)?;
            }
        }
        let manifest = read_manifest()?;
        if git::out(&b.repo, &["rev-parse", "--verify", &reference])? != manifest.train_sha
            || manifest.build != self.name
            || manifest.base != self.base
            || self.cap.is_none()
                && combine::source_parts(std::slice::from_ref(&manifest))?.len() != self.parts.len()
        {
            return Err(format!(
                "tick: artifacts do not match frozen {}",
                self.branch()
            ));
        }
        super::build::verify_manifest_with(
            &b.repo,
            &manifest,
            &b.parts,
            &b.resolutions,
            &b.protected,
        )?;
        Ok(Some(manifest))
    }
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
    tick_mode(repo, config, journal, main, forge, &BTreeMap::new(), false)
}

/// Replay counted native ranges without consuming a CI slot when only updating beta.
fn tick_mode(
    repo: &Path,
    config: &Config,
    journal: &Path,
    main: &Answer,
    forge: &mut impl LandingForge,
    batches: &BTreeMap<String, super::own_replay::NativeBatch>,
    beta_only: bool,
) -> Result<Vec<String>, String> {
    if main.state != State::Green {
        return Ok(vec![
            serde_json::json!({"tick":"wait","main":main.tip,"reason":main.state}).to_string(),
        ]);
    }
    let accept = AcceptGate::new(
        config.accept_dir.clone(),
        config
            .single_seat
            .as_deref()
            .unwrap_or(accept::DEFAULT_SINGLE_SEAT),
    );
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
        let sources = manifests(&config.out, &plan.sources)?;
        (plan, sources)
    } else {
        let ready: Vec<Accepted> = cli::read(&config.parts.to_string_lossy())?;
        let pace = super::train_pace::Pace::read(&journal.with_file_name("train-pace.json"))?;
        let mut all_pulls = forge.open_trains()?;
        all_pulls.retain(|pull| !pace.recovered(&pull.head));
        let pulls: Vec<_> = all_pulls
            .iter()
            .filter(|pull| !pace.parked(&pull.head, main.at))
            .cloned()
            .collect();
        let sources = manifests(&config.out, &all_pulls)?;
        let mut parts = combine::source_parts(&sources)?;
        let mut accepted = Vec::new();
        for mut entry in ready {
            entry.part.check_receipt()?;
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
                if entry.part.own_base.is_none() {
                    entry.part.own_base = batches
                        .get(&entry.part.head)
                        .map(|batch| batch.base.clone());
                }
                accepted.push(entry);
            }
        }
        if beta_only || accepted.iter().any(|row| row.part.own_base.is_some()) {
            if !beta_only && pulls.len() >= 2 {
                return Ok(vec![
                    r#"{"tick":"wait","reason":"two_trains_active"}"#.into()
                ]);
            }
            let eligible = accepted
                .iter()
                .map(|row| row.part.clone())
                .collect::<Vec<_>>();
            let counted = accept::counted_parts(&accept, &eligible)?;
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
    cli::require_base_is_tip(&main.tip, &plan.base)?;
    let bytes = serde_json::to_vec(&plan).map_err(|e| e.to_string())?;
    let detail = serde_json::json!({"tick":"close","plan":plan});
    accept::require(&accept, &plan.parts)?;
    if matches!(config.mode, Mode::Shadow) {
        return Ok(vec![detail.to_string()]);
    }
    if plan.cap.is_none() {
        for part in &plan.parts {
            forge.require_part(part.pr, &part.head)?;
        }
    }
    let b = Build {
        repo: repo.to_owned(),
        base: plan.base.clone(),
        name: plan.name.clone(),
        parts: plan.parts.clone(),
        accept,
        attributes: config.attributes.clone(),
        cap: plan.cap,
        out: config.out.clone(),
        branch: plan.branch(),
        resolutions: Vec::new(),
        protected: config.protected.clone(),
        open: BuildOpen {
            build: plan.name.clone(),
            policy_version: git::POLICY_VERSION.into(),
            base: plan.base.clone(),
            grant_digest: config.grant_digest.clone(),
            snapshot_position: config.snapshot_position,
        },
    };
    let Some(manifest) = plan.build(&b, main, &sources)? else {
        let path = b.out.join(format!("{}.result.json", b.name));
        let result: super::build::BuildResult = cli::read(&path.to_string_lossy())?;
        let waiting = dependency_waiting(&plan, &result.left_out);
        return Ok(vec![
            serde_json::json!({"tick":"wait","reason":"conflicting_batches","waiting":waiting})
                .to_string(),
        ]);
    };
    if plan.cap.is_some() {
        for part in &manifest.parts {
            forge.require_part(part.pr, &part.head)?;
        }
        git::out(
            repo,
            &["update-ref", "refs/heads/beta", &manifest.train_sha],
        )?;
    }
    let waiting = dependency_waiting(&plan, &manifest.left_out);
    if beta_only {
        return Ok(vec![
            serde_json::json!({"tick":"beta","head":manifest.train_sha,"waiting":waiting})
                .to_string(),
        ]);
    }
    forge.require_main(&plan.base)?;
    forge.require_joined(repo, &manifest)?;
    pg_worker_core::run::record_io::atomic_write_private(journal, &bytes)
        .map_err(|e| format!("tick: save pending publication: {e}"))?;
    let replacement = forge.publish(repo, &b.branch, &manifest.train_sha)?;
    for source in &plan.sources {
        forge.supersede(source, &replacement)?;
    }
    std::fs::remove_file(journal).map_err(|e| format!("tick: finish publication: {e}"))?;
    Ok(vec![
        serde_json::json!({"tick":"published","plan":plan,"replacement":replacement,"waiting":waiting}).to_string(),
    ])
}

/// Report the original heads a replay could not apply, with their pinned dependencies.
fn dependency_waiting(plan: &Plan, left_out: &[super::train::LeftOut]) -> Vec<serde_json::Value> {
    left_out
        .iter()
        .filter(|row| row.reason == super::train::Reason::Conflict)
        .filter_map(|row| plan.parts.iter().find(|part| part.pr == row.pr))
        .filter_map(|part| {
            let base = part.own_base.as_deref()?;
            let needs = part
                .parent
                .as_ref()
                .map_or(base, |parent| parent.head.as_str());
            Some(serde_json::json!({"pr":part.pr,"head":part.head,"needs": needs}))
        })
        .collect()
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
