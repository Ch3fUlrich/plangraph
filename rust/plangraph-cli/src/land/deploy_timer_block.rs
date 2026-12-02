use super::deploy::DeployPlan;
use super::deploy_run::RunTarget;
use crate::deploy_manifest::{Manifest, MANIFEST_PATH};
use std::collections::BTreeSet;
use std::path::Path;

pub(super) fn target_name(target: &RunTarget) -> String {
    format!("{}@{}", target.family, target.host)
}

pub(super) fn paired_timer(family: &str) -> Option<String> {
    family
        .strip_suffix(".service")
        .map(|name| format!("{name}.timer"))
}

pub(super) fn blocked_by_timer(
    target: &RunTarget,
    oneshot: bool,
    refused: &BTreeSet<(String, String)>,
) -> Option<String> {
    let timer = paired_timer(&target.family)?;
    (oneshot && refused.contains(&(target.host.clone(), timer.clone()))).then(|| {
        format!(
            "paired timer {timer} on {} was refused at preflight",
            target.host
        )
    })
}

pub(super) fn refused_timers(plan: &DeployPlan) -> BTreeSet<(String, String)> {
    plan.blockers
        .iter()
        .filter(|t| t.family.ends_with(".timer"))
        .filter_map(|t| Some((t.host.clone()?, t.family.clone())))
        .collect()
}

fn is_oneshot(unit: &str) -> bool {
    let mut service = false;
    let mut oneshot = false;
    for line in unit.lines().map(str::trim) {
        if line.starts_with('[') {
            service = line == "[Service]";
        } else if service {
            if let Some(("Type", value)) = line.split_once('=').map(|(k, v)| (k.trim(), v.trim())) {
                // systemd uses the last Type in its Service section.
                oneshot = value == "oneshot";
            }
        }
    }
    oneshot
}

fn landed_source(repo: &Path, rev: &str, path: &str) -> Result<String, String> {
    let source = super::git::bytes(repo, &["show", &format!("{rev}:{path}")])?;
    String::from_utf8(source).map_err(|error| format!("{path} at {rev} is not UTF-8: {error}"))
}

pub(super) fn landed_oneshots(
    repo: &Path,
    rev: &str,
    targets: &[RunTarget],
    refused: &BTreeSet<(String, String)>,
) -> Result<BTreeSet<String>, String> {
    let candidates: BTreeSet<_> = targets
        .iter()
        .filter(|target| blocked_by_timer(target, true, refused).is_some())
        .map(|target| &target.family)
        .collect();
    let mut oneshots = BTreeSet::new();
    if candidates.is_empty() {
        return Ok(oneshots);
    }
    // Older landed trees can lack a manifest. A present but invalid manifest
    // cannot establish where a service came from.
    let entry = super::git::out(repo, &["ls-tree", "--name-only", rev, "--", MANIFEST_PATH])?;
    let manifest = if entry.is_empty() {
        None
    } else {
        Some(
            Manifest::parse(&landed_source(repo, rev, MANIFEST_PATH)?)
                .map_err(|error| format!("{MANIFEST_PATH} at {rev}: {error}"))?,
        )
    };
    for family in candidates {
        let folder = match &manifest {
            None => "deploy/systemd".to_owned(),
            Some(manifest) => {
                let mut entries = manifest
                    .unit
                    .iter()
                    .filter(|entry| entry.not_deployed.is_none() && entry.files.contains(family));
                let entry = entries.next().ok_or_else(|| {
                    format!("{MANIFEST_PATH} at {rev} declares no deployed source for {family}")
                })?;
                if entries.next().is_some() {
                    return Err(format!(
                        "{MANIFEST_PATH} at {rev} has ambiguous sources for {family}"
                    ));
                }
                entry.source_dir()
            }
        };
        let unit = landed_source(repo, rev, &format!("{folder}/{family}"))?;
        if is_oneshot(&unit) {
            oneshots.insert(family.clone());
        }
    }
    Ok(oneshots)
}
