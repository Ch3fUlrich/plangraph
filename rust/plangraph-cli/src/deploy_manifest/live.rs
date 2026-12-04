//! Deployment status from observed host facts and installer evidence.
use super::stamp::{sha256_bytes, ArtifactRecord};
use super::systemd::{Properties, Systemctl};
use super::{on_roles, BinaryEntry, Manifest, Scope, UnitEntry};
use crate::host_sync::release::{binary_dir, executable};
use crate::land::deploy_derive::{binary_family, unit_family};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Live {
    Live,
    Missing,
    Stale,
    Inactive,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub key: String,
    pub state: Live,
    pub reason: String,
}

impl Entry {
    fn new(key: String, status: Result<(), UnitIssue>) -> Self {
        let (state, reason) = match status {
            Ok(()) => (Live::Live, String::new()),
            Err(UnitIssue(state, reason)) => (state, reason),
        };
        Self { key, state, reason }
    }
}

/// Installer evidence keyed by manager scope and installed family name.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnitProof {
    pub sources: BTreeMap<String, String>,
    pub installed: BTreeMap<String, String>,
    pub invocation: String,
}

pub trait HostFacts {
    fn read_file(&self, path: &Path) -> Result<Vec<u8>, String>;
    fn unit_proof(&self, scope: Scope, enabled: &str) -> Result<Option<UnitProof>, String>;
    fn home(&self) -> &Path;
    fn release_stamp(&self) -> Option<&str>;
    fn artifact_record(&self, name: &str) -> Option<&ArtifactRecord>;
    fn executable_hash(&self, path: &Path) -> Result<String, String>;
}

#[derive(Debug)]
pub struct UnitIssue(pub Live, pub String);

pub struct UnitRevision {
    pub sources: BTreeMap<String, String>,
    pub installed: BTreeMap<String, String>,
    members: BTreeMap<String, String>,
    proof: Option<UnitProof>,
}

/// Compare every checkout source and loaded fragment, using rendered output hashes where required.
pub fn unit_revision(
    entry: &UnitEntry,
    checkout: &Path,
    manager: &dyn Systemctl,
    facts: &dyn HostFacts,
) -> Result<UnitRevision, UnitIssue> {
    let enabled = entry.installed_enable_unit().map_err(unknown)?;
    let source_dir = checkout.join(entry.source_dir());
    let sources: BTreeMap<_, _> = entry
        .files
        .iter()
        .map(|name| digest(facts, &source_dir.join(name)).map(|hash| (name.clone(), hash)))
        .collect::<Result<_, _>>()?;
    let proof = facts.unit_proof(entry.scope, enabled).map_err(unknown)?;
    let (names, expected) = match &entry.installer {
        Some(installer) => {
            let proof = proof
                .as_ref()
                .ok_or_else(|| unknown("rendered unit revision proof is missing".into()))?;
            let declared: BTreeSet<_> = installer.renders.iter().collect();
            if declared.len() != installer.renders.len()
                || proof.installed.keys().collect::<BTreeSet<_>>() != declared
            {
                return Err(unknown(
                    "rendered unit proof does not identify every declared output".into(),
                ));
            }
            if proof.sources != sources {
                return Err(UnitIssue(
                    Live::Stale,
                    "rendered outputs were built from different sources".into(),
                ));
            }
            (&installer.renders, &proof.installed)
        }
        None => (&entry.files, &sources),
    };
    let mut installed = BTreeMap::new();
    let mut members = BTreeMap::new();
    for name in names {
        let text = manager.show(entry.scope, name).map_err(unknown)?;
        let props = Properties::parse(&text);
        match props.get("LoadState") {
            Some("loaded") => {}
            Some("not-found") => {
                return Err(UnitIssue(Live::Missing, format!("{name} is missing")))
            }
            _ => return Err(unknown(format!("{name} has no loaded unit state"))),
        }
        match props.get("NeedDaemonReload") {
            Some("no") => {}
            Some("yes") => {
                return Err(UnitIssue(
                    Live::Stale,
                    format!("{name} needs daemon reload"),
                ))
            }
            _ => return Err(unknown(format!("{name} has no daemon reload state"))),
        }
        let path = props
            .get("FragmentPath")
            .map(Path::new)
            .filter(|path| path.is_absolute())
            .ok_or_else(|| unknown(format!("{name} has no absolute FragmentPath")))?;
        let hash = digest(facts, path)?;
        if expected.get(name) != Some(&hash) {
            return Err(UnitIssue(
                Live::Stale,
                format!("{name} loaded fragment differs from expected revision"),
            ));
        }
        installed.insert(name.clone(), hash);
        members.insert(name.clone(), text);
    }
    Ok(UnitRevision {
        sources,
        installed,
        members,
        proof,
    })
}

fn unknown(reason: String) -> UnitIssue {
    UnitIssue(Live::Unknown, reason)
}

fn digest(facts: &dyn HostFacts, path: &Path) -> Result<String, UnitIssue> {
    let bytes = facts.read_file(path).map_err(unknown)?;
    Ok(sha256_bytes(&bytes))
}

fn require_active(props: &Properties<'_>, unit: &str) -> Result<(), UnitIssue> {
    match props.get("ActiveState") {
        Some("active") => Ok(()),
        Some(activity) => Err(UnitIssue(Live::Inactive, format!("{unit} is {activity}"))),
        None => Err(unknown(format!("{unit} has no ActiveState"))),
    }
}

fn completed(props: &Properties<'_>) -> bool {
    let value = |key| props.get(key).and_then(|text| text.parse::<u64>().ok());
    props.get("ActiveState") == Some("inactive")
        && props.get("Result") == Some("success")
        && props.get("ExecMainStatus") == Some("0")
        && matches!(
            (value("ExecMainStartTimestampMonotonic"), value("ExecMainExitTimestampMonotonic")),
            (Some(start), Some(exit)) if start > 0 && exit >= start
        )
}

pub(super) fn unit_live(
    entry: &UnitEntry,
    checkout: &Path,
    manager: &dyn Systemctl,
    facts: &dyn HostFacts,
) -> Result<(), UnitIssue> {
    let revision = unit_revision(entry, checkout, manager, facts)?;
    let enabled = entry.installed_enable_unit().map_err(unknown)?;
    let props = |unit: &str| {
        revision
            .members
            .get(unit)
            .map(|text| Properties::parse(text))
            .ok_or_else(|| unknown(format!("{unit} has no loaded revision")))
    };
    let enabled_props = props(enabled)?;
    require_active(&enabled_props, enabled)?;
    let observed = if enabled.ends_with(".timer") {
        let service = entry
            .installed_service_unit()
            .ok_or_else(|| unknown(format!("{enabled} has no declared service")))?;
        let service_props = props(&service)?;
        if !completed(&service_props) {
            return Err(UnitIssue(
                Live::Inactive,
                format!("{service} has no completed successful run"),
            ));
        }
        service_props
    } else {
        enabled_props
    };
    let proof = revision
        .proof
        .ok_or_else(|| unknown(format!("{enabled} has no installer proof")))?;
    if proof.sources != revision.sources || proof.installed != revision.installed {
        return Err(UnitIssue(
            Live::Stale,
            format!("{enabled} installer proof has a different revision"),
        ));
    }
    let invocation = observed
        .get("InvocationID")
        .filter(|id| id.bytes().any(|byte| byte != b'0'))
        .ok_or_else(|| unknown(format!("{enabled} has no observed invocation")))?;
    if invocation != proof.invocation {
        return Err(UnitIssue(
            Live::Stale,
            format!("{enabled} installer proof has a different invocation"),
        ));
    }
    Ok(())
}

/// Check the recorded binary at every applicable consumer path.
pub fn binary_live(
    entry: &BinaryEntry,
    roles: &BTreeSet<String>,
    facts: &dyn HostFacts,
) -> Result<(), UnitIssue> {
    let name = executable(&entry.bin);
    let paths = if entry.install_paths.is_empty() {
        vec![binary_dir(facts.home()).join(&name)]
    } else {
        entry
            .install_paths_on(roles)
            .into_iter()
            .map(|path| match path.strip_prefix("~/") {
                Some(relative) => facts.home().join(relative),
                None => Path::new(path).to_path_buf(),
            })
            .collect()
    };
    if paths.is_empty() {
        return Err(unknown(format!(
            "{name} has no install path for the host roles"
        )));
    }
    let stamp = facts
        .release_stamp()
        .ok_or_else(|| unknown("checkout release stamp is unavailable".into()))?;
    let record = facts
        .artifact_record(&name)
        .filter(|record| record.release_stamp == stamp)
        .ok_or_else(|| {
            UnitIssue(
                Live::Stale,
                format!("{name} has no artifact record for this release"),
            )
        })?;
    let failures: Vec<_> = paths
        .iter()
        .filter_map(|path| match facts.executable_hash(path) {
            Ok(hash) if hash == record.sha256 => None,
            Ok(_) => Some(format!(
                "{} differs from the artifact record",
                path.display()
            )),
            Err(reason) => Some(reason),
        })
        .collect();
    if !failures.is_empty() {
        return Err(UnitIssue(Live::Stale, failures.join(", ")));
    }
    Ok(())
}

/// Report evidence for the role-applicable families selected by the deploy plan.
pub fn read_live(
    manifest: &Manifest,
    marked: &BTreeSet<String>,
    checkout: &Path,
    roles: &BTreeSet<String>,
    manager: &dyn Systemctl,
    facts: &dyn HostFacts,
) -> Vec<Entry> {
    manifest
        .units_for(roles)
        .into_iter()
        .filter(|entry| unit_family(entry).skip.is_none())
        .map(|entry| {
            Entry::new(
                unit_key(&entry.name),
                unit_live(entry, checkout, manager, facts),
            )
        })
        .chain(
            manifest
                .binary
                .iter()
                .filter(|entry| {
                    on_roles(&entry.hosts, roles) && binary_family(entry, marked).skip.is_none()
                })
                .map(|entry| {
                    Entry::new(
                        format!("binary:{}/{}", entry.package, entry.bin),
                        binary_live(entry, roles, facts),
                    )
                }),
        )
        .collect()
}

pub(crate) fn unit_key(name: &str) -> String {
    format!("unit:{name}")
}
