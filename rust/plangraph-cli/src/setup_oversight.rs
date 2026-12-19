//! Setup uses the unit sources and enable target in the deployment manifest.
use super::{apply, Entry, Mode};
use crate::deploy_manifest::{Manifest, Scope};
use std::{path::Path, process::Command};

pub(super) const COMPONENT: &str = "plangraph-oversight-check";
const SOURCES: [(&str, &str); 3] = [
    (
        "pg-oversight.service",
        include_str!("../../../deploy/systemd/pg-oversight.service"),
    ),
    (
        "plangraph-oversight-check.service",
        include_str!("../../../deploy/systemd/plangraph-oversight-check.service"),
    ),
    (
        "plangraph-oversight-check.timer",
        include_str!("../../../deploy/systemd/plangraph-oversight-check.timer"),
    ),
];

/// Install or inspect the Keeper timer, its service, and the host oversight dependency.
pub(super) fn run(home: &Path, mode: Mode) -> (i32, Vec<String>) {
    let mut rows = Vec::new();
    match configure(home, mode, &mut rows) {
        Ok(()) if mode == Mode::Check && rows.iter().any(|row| row.ends_with(" drift")) => {
            (1, rows)
        }
        Ok(()) => (0, rows),
        Err(error) => {
            rows.push(format!("{COMPONENT} {error}"));
            (2, rows)
        }
    }
}

/// Stage the units before asking systemd to load them and enable the Keeper timer.
fn configure(home: &Path, mode: Mode, rows: &mut Vec<String>) -> Result<(), String> {
    let manifest = Manifest::parse(include_str!("../../../deploy/manifest.toml"))?;
    let family = manifest
        .unit
        .iter()
        .find(|unit| unit.name == COMPONENT && unit.scope == Scope::User)
        .ok_or("user unit family missing from deployment manifest")?;
    let oversight_service = manifest
        .unit
        .iter()
        .find(|unit| unit.name == "pg-oversight" && unit.scope == Scope::User)
        .and_then(|unit| unit.installed_service_unit())
        .ok_or("pg-oversight service missing from deployment manifest")?;
    for file in std::iter::once(&oversight_service).chain(&family.files) {
        let (_, source) = SOURCES
            .iter()
            .find(|(name, _)| name == file)
            .ok_or("unit source missing")?;
        let target = format!(".config/systemd/user/{file}");
        let entry = Entry {
            platforms: Vec::new(),
            architectures: Vec::new(),
            explicit: true,
            component: COMPONENT.into(),
            target,
            format: "text".into(),
            content: (*source).into(),
            artifact: None,
        };
        let result = apply(home, &home.join(&entry.target), &entry, mode)?;
        rows.push(format!("{COMPONENT} {} {result}", entry.target));
    }
    let timer = family.installed_enable_unit()?;
    if mode == Mode::Check {
        if !systemctl(&["is-enabled", "--quiet", timer])? {
            rows.push(format!("{COMPONENT} {timer} drift"));
        }
    } else if mode == Mode::Apply {
        let service = family
            .installed_service_unit()
            .ok_or("service unit missing")?;
        for args in [
            &["daemon-reload"][..],
            &["enable", "--now", timer],
            &["start", service.as_str()],
        ] {
            if !systemctl(args)? {
                return Err(format!("systemctl --user {} failed", args.join(" ")));
            }
        }
    }
    Ok(())
}

/// Run the installed user manager for the account issuing setup.
fn systemctl(args: &[&str]) -> Result<bool, String> {
    Command::new("systemctl")
        .arg("--user")
        .args(args)
        .output()
        .map(|output| output.status.success())
        .map_err(|error| format!("systemctl --user: {error}"))
}
