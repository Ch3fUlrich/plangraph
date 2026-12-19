//! Persist and publish one selection against its frozen train head.
use super::{Config, Mode, Recovery};
use crate::land::accept::{self, AcceptGate};
use crate::land::cli::{self, Build};
use crate::land::main_state::Answer;
use crate::land::tick_forge::{LandingForge, Pull};
use crate::land::train::{BuildOpen, Manifest, PartIn};
use crate::land::{build, combine, git, tick_recovery, train, train_pace};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::Path;

#[derive(Serialize, Deserialize)]
pub(super) struct Plan {
    pub(super) base: String,
    pub(super) name: String,
    pub(super) parts: Vec<PartIn>,
    pub(super) sources: Vec<Pull>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) cap: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) recovery: Option<Recovery>,
}

enum BuildAttempt {
    Published(Box<Manifest>),
    Waiting(build::BuildResult),
}

impl Plan {
    /// Address this frozen selection by its base, parts and source PRs for retry.
    pub(super) fn new(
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
            recovery: None,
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
    ) -> Result<BuildAttempt, String> {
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
            } else if let Some(waiting) = cli::build_scheduled_train(
                b,
                &main.state,
                &main.tip,
                if self.recovery.is_some() {
                    &[]
                } else {
                    sources
                },
            )? {
                return Ok(BuildAttempt::Waiting(waiting));
            }
            if git::require_absent_ref(&b.repo, &reference).is_ok() {
                let path = b.out.join(format!("{}.result.json", b.name));
                return cli::read(&path.to_string_lossy()).map(BuildAttempt::Waiting);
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
        build::verify_manifest_with(&b.repo, &manifest, &b.parts, &b.resolutions, &b.protected)?;
        Ok(BuildAttempt::Published(Box::new(manifest)))
    }
}

/// Release a saved recovery before reading stale source manifests after main has advanced.
pub(super) fn cancel_stale_recovery_base(
    journal: &Path,
    plan: &Plan,
    tip: &str,
    forge: &mut impl LandingForge,
) -> Result<Option<Vec<String>>, String> {
    let Some(recovery) = plan.recovery.as_ref().filter(|_| plan.base != tip) else {
        return Ok(None);
    };
    let source = plan.sources.first().ok_or("tick: missing red source")?;
    if forge.recovery_retired(source, recovery)? {
        record_recovery(journal, source, recovery)?;
    }
    std::fs::remove_file(journal)
        .map_err(|error| format!("tick: cancel stale recovery: {error}"))?;
    Ok(Some(vec![serde_json::json!({"tick":"wait","reason":"recovery_base_changed","base":plan.base,"main":tip}).to_string()]))
}

/// Complete publication or resume the same selected replacement after a forge failure.
#[allow(clippy::too_many_arguments)]
pub(super) fn finish_plan(
    repo: &Path,
    config: &Config,
    journal: &Path,
    main: &Answer,
    forge: &mut impl LandingForge,
    accept: AcceptGate,
    plan: Plan,
    sources: &[Manifest],
    beta_only: bool,
) -> Result<Vec<String>, String> {
    cli::require_base_is_tip(&main.tip, &plan.base)?;
    let accept = if beta_only {
        accept.for_promotion()
    } else {
        accept
    };
    if matches!(config.mode, Mode::Shadow) {
        if !plan.parts.is_empty() {
            accept::require(&accept, &plan.parts)?;
        }
        return Ok(vec![
            serde_json::json!({"tick":"close","plan":plan}).to_string()
        ]);
    }
    if let Some(result) = stale_recovery(journal, forge, &plan)? {
        return Ok(result);
    }
    if plan.parts.is_empty() && plan.recovery.is_some() {
        forge.require_main(&plan.base)?;
        return settle_recovery(journal, forge, &plan, None);
    }
    accept::require(&accept, &plan.parts)?;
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
    let manifest = match plan.build(&b, main, sources)? {
        BuildAttempt::Published(manifest) => manifest,
        BuildAttempt::Waiting(result) => {
            let waiting = dependency_waiting(&plan, &result.left_out);
            return Ok(vec![
                serde_json::json!({"tick":"wait","reason":"conflicting_batches","waiting":waiting})
                    .to_string(),
            ]);
        }
    };
    if plan.cap.is_some() {
        for part in &manifest.parts {
            forge.require_part(part.pr, &part.head)?;
        }
        if beta_only {
            git::out(
                repo,
                &["update-ref", "refs/heads/beta", &manifest.train_sha],
            )?;
        }
    }
    let waiting = dependency_waiting(&plan, &manifest.left_out);
    if beta_only {
        return Ok(vec![
            serde_json::json!({"tick":"beta","head":manifest.train_sha,"waiting":waiting})
                .to_string(),
        ]);
    }
    forge.require_main(&plan.base)?;
    if let Some(recovery) = &plan.recovery {
        forge.require_failed_targets(repo, &manifest, &recovery.tests)?;
        if let Some(result) = stale_recovery(journal, forge, &plan)? {
            return Ok(result);
        }
    } else {
        forge.require_joined(repo, &manifest)?;
    }
    save_plan(journal, &plan)?;
    let replacement = forge.publish(repo, &b.branch, &manifest.train_sha)?;
    if plan.recovery.is_some() {
        return settle_recovery(journal, forge, &plan, Some(&replacement));
    }
    for source in &plan.sources {
        forge.supersede(source, &replacement)?;
    }
    std::fs::remove_file(journal).map_err(|e| format!("tick: finish publication: {e}"))?;
    Ok(vec![
        serde_json::json!({"tick":"published","plan":plan,"replacement":replacement,"waiting":waiting}).to_string(),
    ])
}

/// Release a frozen recovery when its original failure is no longer the current observation.
fn stale_recovery(
    journal: &Path,
    forge: &mut impl LandingForge,
    plan: &Plan,
) -> Result<Option<Vec<String>>, String> {
    let Some(recovery) = &plan.recovery else {
        return Ok(None);
    };
    let source = plan.sources.first().ok_or("tick: missing red source")?;
    if forge.recovery_current(source, recovery)? {
        return Ok(None);
    }
    std::fs::remove_file(journal)
        .map_err(|error| format!("tick: cancel stale recovery: {error}"))?;
    Ok(Some(vec![
        serde_json::json!({"tick":"wait","reason":"red_observation_changed","source":source})
            .to_string(),
    ]))
}

/// Persist exact recovery inputs before publication or retirement can have a visible effect.
pub(super) fn save_plan(journal: &Path, plan: &Plan) -> Result<(), String> {
    let bytes = serde_json::to_vec(plan).map_err(|e| e.to_string())?;
    pg_worker_core::run::record_io::atomic_write_private(journal, &bytes)
        .map_err(|e| format!("tick: save pending publication: {e}"))
}

/// Record the retirement and park the failed heads before releasing the journal.
fn settle_recovery(
    journal: &Path,
    forge: &mut impl LandingForge,
    plan: &Plan,
    replacement: Option<&Pull>,
) -> Result<Vec<String>, String> {
    let recovery = plan.recovery.as_ref().ok_or("tick: missing recovery")?;
    let source = plan.sources.first().ok_or("tick: missing red source")?;
    forge.retire_red(source, replacement, recovery)?;
    record_recovery(journal, source, recovery)?;
    std::fs::remove_file(journal).map_err(|e| format!("tick: finish recovery: {e}"))?;
    Ok(vec![tick_recovery::report(source, replacement, recovery)])
}

/// Persist the exact retirement and parked batches, including when resuming after a base change.
fn record_recovery(journal: &Path, source: &Pull, recovery: &Recovery) -> Result<(), String> {
    let pace_path = journal.with_file_name("train-pace.json");
    let mut pace = train_pace::Pace::read(&pace_path)?;
    pace.record(&source.head, false);
    for part in &recovery.dropped {
        pace.park_part(part.clone());
    }
    pace.record_recovery(source.head.clone());
    pace.save(&pace_path)
}

/// Report the original heads a replay could not apply, with their pinned dependencies.
fn dependency_waiting(plan: &Plan, left_out: &[train::LeftOut]) -> Vec<serde_json::Value> {
    left_out
        .iter()
        .filter(|row| row.reason == train::Reason::Conflict)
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

#[cfg(test)]
#[path = "tick_plan_tests.rs"]
mod tests;
