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

pub(super) fn landed_oneshots(
    repo: &Path,
    rev: &str,
    targets: &[RunTarget],
    refused: &BTreeSet<(String, String)>,
) -> BTreeSet<String> {
    let candidates: BTreeSet<_> = targets
        .iter()
        .filter(|target| blocked_by_timer(target, true, refused).is_some())
        .map(|target| &target.family)
        .collect();
    if candidates.is_empty() {
        return BTreeSet::new();
    }
    let manifest = super::git::out(repo, &["show", &format!("{rev}:{MANIFEST_PATH}")])
        .ok()
        .and_then(|text| Manifest::parse(&text).ok());
    candidates
        .into_iter()
        .filter(|family| {
            let folder = manifest
                .iter()
                .flat_map(|m| &m.unit)
                .find(|entry| entry.files.iter().any(|file| file == *family))
                .map_or_else(|| "deploy/systemd".to_owned(), |entry| entry.source_dir());
            super::git::out(repo, &["show", &format!("{rev}:{folder}/{family}")])
                .is_ok_and(|text| is_oneshot(&text))
        })
        .cloned()
        .collect()
}
