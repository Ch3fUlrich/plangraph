//! A per-family application journal for an explicit deployment runner.
use super::ledger::Pins;
use super::live::UnitProof;
use super::stamp::{committed_blob, sha256_bytes, ReleaseStamp};
use super::{Manifest, Scope, UnitEntry, MANIFEST_PATH};
use crate::{atomic, runner::download::valid_hash};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::{fs, io};

const SCHEMA: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct InstallTarget {
    pub host: String,
    pub family: String,
    pub unit: String,
    pub scope: Scope,
    pub head: String,
    pub pins: Pins,
}

pub struct InstallPlan {
    pub target: InstallTarget,
    pub entry: UnitEntry,
    /// Unit source bytes from the pinned commit, keyed by manifest file name.
    pub sources: BTreeMap<String, Vec<u8>>,
}

pub trait InstallRunner {
    /// Install the pinned sources. A retry may call this after a partial installation.
    fn install(&mut self, plan: &InstallPlan) -> Result<(), String>;
    /// Read every installed member's digest from the destination.
    fn installed_hashes(&self, plan: &InstallPlan) -> Result<BTreeMap<String, String>, String>;
    /// Restart the pinned target and return the invocation used for its first-run proof.
    fn restart(&mut self, plan: &InstallPlan) -> Result<String, String>;
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum PendingPhase {
    Installing,
    Restarting { installed: BTreeMap<String, String> },
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Pending {
    pub target: InstallTarget,
    pub sources: BTreeMap<String, String>,
    pub started_at: i64,
    pub phase: PendingPhase,
    pub last_error: Option<String>,
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ApplicationLedger {
    pub target: InstallTarget,
    pub proof: UnitProof,
    pub started_at: i64,
    pub applied_at: i64,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ApplicationState {
    pub schema: u32,
    pub pending: Option<Pending>,
    pub applied: Option<ApplicationLedger>,
}

#[derive(Debug)]
pub enum InstallRun {
    Checked {
        target: InstallTarget,
        pending: Option<Pending>,
    },
    Applied(ApplicationLedger),
    Failed(String),
    Usage,
}

impl InstallRun {
    pub fn exit_code(&self) -> i32 {
        match self {
            Self::Checked { .. } | Self::Applied(_) => 0,
            Self::Failed(_) => 1,
            Self::Usage => 2,
        }
    }
}

/// Check or apply one manifest family, using a state path dedicated to that host and family.
/// Check reads the committed plan and journal without calling the runner or taking a write lock.
///
/// This is the engine only; no production deploy calls it yet. `land/deploy_host.rs` still
/// performs host installs itself and `deploy_manifest/report.rs` returns `Ok(None)` from
/// `unit_proof`, so the recorded ledger is not read. Wiring follow-up: route the host install
/// path through an `InstallRunner` over this journal and publish/read its proof from `report.rs`.
pub fn run(
    repo: &Path,
    state_path: &Path,
    host: &str,
    family: &str,
    args: &[&str],
    runner: &mut dyn InstallRunner,
) -> InstallRun {
    let apply = match args {
        ["--check"] => false,
        ["--apply"] => true,
        _ => return InstallRun::Usage,
    };
    let result = InstallPlan::load(repo, host, family).and_then(|plan| {
        if apply {
            apply_plan(state_path, plan, runner).map(InstallRun::Applied)
        } else {
            let state = read_state(state_path, &plan)?;
            Ok(InstallRun::Checked {
                target: plan.target,
                pending: state.pending,
            })
        }
    });
    result.unwrap_or_else(|error| InstallRun::Failed(format!("{host}/{family}: {error}")))
}

impl InstallPlan {
    fn load(repo: &Path, host: &str, family: &str) -> Result<Self, String> {
        let release = ReleaseStamp::from_repo(repo).map_err(|error| error.to_string())?;
        let read = |path: &str| {
            committed_blob(repo, &release.head, path)
                .map_err(|error| error.to_string())?
                .ok_or_else(|| format!("{path} is missing at {}", release.head))
        };
        let manifest = read(MANIFEST_PATH)?;
        let manifest =
            Manifest::parse(std::str::from_utf8(&manifest).map_err(|error| error.to_string())?)?;
        let entry = manifest
            .unit
            .into_iter()
            .find(|entry| entry.name == family && entry.not_deployed.is_none())
            .ok_or_else(|| format!("{family} is not a deployable manifest family"))?;
        let dir = entry.source_dir();
        let sources = entry
            .files
            .iter()
            .map(|file| read(&format!("{dir}/{file}")).map(|bytes| (file.clone(), bytes)))
            .collect::<Result<_, _>>()?;
        let target = InstallTarget {
            host: host.into(),
            family: entry.name.clone(),
            unit: entry.installed_enable_unit()?.into(),
            scope: entry.scope,
            pins: Pins::from(&release),
            head: release.head,
        };
        Ok(Self {
            target,
            entry,
            sources,
        })
    }

    fn source_hashes(&self) -> BTreeMap<String, String> {
        self.sources
            .iter()
            .map(|(file, bytes)| (file.clone(), sha256_bytes(bytes)))
            .collect()
    }

    fn validate_installed(
        &self,
        sources: &BTreeMap<String, String>,
        installed: &BTreeMap<String, String>,
    ) -> Result<(), String> {
        let Some(installer) = &self.entry.installer else {
            return (installed == sources)
                .then_some(())
                .ok_or_else(|| "installed unit hashes differ from the pinned sources".into());
        };
        let expected: BTreeSet<_> = installer.renders.iter().collect();
        if expected.len() != installer.renders.len()
            || installed.keys().collect::<BTreeSet<_>>() != expected
            || !installed.values().all(|hash| valid_hash(hash))
        {
            return Err("installed hashes must identify every declared rendered output".into());
        }
        Ok(())
    }
}

fn read_state(path: &Path, plan: &InstallPlan) -> Result<ApplicationState, String> {
    atomic::regular(path).map_err(|error| state_error(path, error))?;
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(ApplicationState {
                schema: SCHEMA,
                pending: None,
                applied: None,
            });
        }
        Err(error) => return Err(state_error(path, error)),
    };
    let state: ApplicationState =
        serde_json::from_slice(&bytes).map_err(|error| state_error(path, error))?;
    if state.schema != SCHEMA {
        return Err(state_error(path, "unsupported application schema"));
    }
    if state.applied.as_ref().is_some_and(|applied| {
        applied.target.host != plan.target.host || applied.target.family != plan.target.family
    }) {
        return Err(state_error(
            path,
            "application ledger belongs to another host or family",
        ));
    }
    if let Some(pending) = &state.pending {
        if pending.target != plan.target || pending.sources != plan.source_hashes() {
            return Err(state_error(
                path,
                format!(
                    "pending apply for {}/{} pins checkout {}; requested checkout {}",
                    pending.target.host,
                    pending.target.family,
                    pending.target.head,
                    plan.target.head,
                ),
            ));
        }
    }
    Ok(state)
}

fn save_state(path: &Path, state: &ApplicationState) -> Result<(), String> {
    let bytes = serde_json::to_vec(state).map_err(|error| state_error(path, error))?;
    atomic::write(path, &bytes).map_err(|error| state_error(path, error))
}

fn state_error(path: &Path, error: impl std::fmt::Display) -> String {
    format!("application state {}: {error}", path.display())
}

fn apply_plan(
    path: &Path,
    plan: InstallPlan,
    runner: &mut dyn InstallRunner,
) -> Result<ApplicationLedger, String> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent).map_err(|error| state_error(path, error))?;
    }
    let _lock = atomic::lock(path).map_err(|error| state_error(path, error))?;
    let mut state = read_state(path, &plan)?;
    let mut pending = state.pending.take().unwrap_or_else(|| Pending {
        target: plan.target.clone(),
        sources: plan.source_hashes(),
        started_at: chrono::Utc::now().timestamp(),
        phase: PendingPhase::Installing,
        last_error: None,
    });

    let result = apply_pending(path, &mut state, &plan, &mut pending, runner);
    let proof = match result {
        Ok(proof) => proof,
        Err(error) => {
            pending.last_error = Some(error.clone());
            state.pending = Some(pending);
            return match save_state(path, &state) {
                Ok(()) => Err(error),
                Err(save_error) => Err(format!("{error}; recording failure: {save_error}")),
            };
        }
    };
    let ledger = ApplicationLedger {
        target: pending.target,
        proof,
        started_at: pending.started_at,
        applied_at: chrono::Utc::now().timestamp(),
    };
    state.pending = None;
    state.applied = Some(ledger);
    // Completion and removal of pending publish together, even if a caller is interrupted.
    save_state(path, &state)?;
    Ok(state.applied.unwrap())
}

fn apply_pending(
    path: &Path,
    state: &mut ApplicationState,
    plan: &InstallPlan,
    pending: &mut Pending,
    runner: &mut dyn InstallRunner,
) -> Result<UnitProof, String> {
    let installed = match &pending.phase {
        PendingPhase::Restarting { installed }
            if plan.validate_installed(&pending.sources, installed).is_ok()
                && runner.installed_hashes(plan).as_ref() == Ok(installed) =>
        {
            installed.clone()
        }
        _ => {
            pending.phase = PendingPhase::Installing;
            state.pending = Some(pending.clone());
            save_state(path, state)?;
            runner.install(plan)?;
            let installed = runner.installed_hashes(plan)?;
            plan.validate_installed(&pending.sources, &installed)?;
            installed
        }
    };
    pending.phase = PendingPhase::Restarting {
        installed: installed.clone(),
    };
    state.pending = Some(pending.clone());
    save_state(path, state)?;
    // A crash between restart and ledger publication can replay the restart.
    let invocation = runner.restart(plan)?;
    let invocation = invocation.trim();
    if invocation.is_empty() || invocation == "n/a" {
        return Err("restart returned no invocation".into());
    }
    if runner.installed_hashes(plan)? != installed {
        return Err("installed unit hashes changed during restart".into());
    }
    Ok(UnitProof {
        sources: pending.sources.clone(),
        installed,
        invocation: invocation.into(),
    })
}
