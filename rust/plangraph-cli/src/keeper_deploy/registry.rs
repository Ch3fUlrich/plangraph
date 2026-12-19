//! Render the landed Keeper unit's release registry into its protected deploy drop-in.
use super::KEEPER;
use crate::deploy_manifest::{scan::systemd_words, stamp::committed_blob, Manifest, MANIFEST_PATH};
use pg_worker_core::{fast_check_stamp::full::REGISTRY_ENV, hosts::HostRegistry};
use std::path::{Path, PathBuf};

/// Read the unit declared by the landed manifest and bind its registry for the new invocation.
pub(super) fn render(repo: &Path, rev: &str, required: bool) -> Result<Option<String>, String> {
    let read = |path: &str| {
        committed_blob(repo, rev, path)
            .map_err(|_| format!("Keeper deploy cannot read {path} from the candidate revision"))?
            .map(|bytes| {
                String::from_utf8(bytes).map_err(|_| format!("Keeper deploy {path} is not UTF-8"))
            })
            .transpose()
    };
    let Some(manifest) = read(MANIFEST_PATH)? else {
        return if required {
            Err("Keeper deploy missing landed manifest".into())
        } else {
            Ok(None)
        };
    };
    let manifest = Manifest::parse(&manifest)?;
    let entry = manifest
        .unit
        .iter()
        .find(|entry| {
            entry.not_deployed.is_none() && entry.installed_enable_unit().ok() == Some(KEEPER)
        })
        .ok_or("Keeper unit is missing from the landed deploy manifest")?;
    let unit = read(&format!("{}/{KEEPER}", entry.source_dir()))?
        .ok_or("Keeper unit is missing from the candidate revision")?;
    let mut assignments = unit
        .lines()
        .filter_map(|line| line.trim().strip_prefix("Environment="))
        .flat_map(systemd_words)
        .filter_map(|word| {
            word.split_once('=')
                .filter(|(key, _)| *key == REGISTRY_ENV)
                .map(|(_, value)| value.to_owned())
        });
    let Some(declared) = assignments.next() else {
        return if required {
            Err("landed Keeper unit does not declare PG_LANDING_HOSTS".into())
        } else {
            Ok(None)
        };
    };
    if declared.is_empty() {
        return Err("Keeper unit declares an empty PG_LANDING_HOSTS".into());
    }
    if assignments.next().is_some() {
        return Err("landed Keeper unit declares PG_LANDING_HOSTS more than once".into());
    }
    let home = std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
        .ok_or("Keeper deployment has no HOME")?;
    let default = declared
        .strip_prefix("%h/")
        .map_or_else(|| PathBuf::from(&declared), |relative| home.join(relative));
    let path = crate::site::config::resolve_hosts_path(&|name| std::env::var(name).ok())
        .ok_or("Keeper deployment could not resolve the host registry")?;
    let hosts = HostRegistry::load(&path)
        .map_err(|_| "Keeper landing host registry is missing or invalid")?;
    if !hosts
        .hosts
        .iter()
        .any(|host| host.repos.contains_key("plangraph"))
    {
        return Err("Keeper landing host registry has no plangraph checkouts".into());
    }
    let value = if path == default {
        declared
    } else {
        path.to_str()
            .filter(|text| path.is_absolute() && !text.chars().any(char::is_control))
            .ok_or("Keeper landing host registry must have an absolute UTF-8 path")?
            .replace('%', "%%")
    };
    let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
    Ok(Some(format!(
        "\n[Service]\nEnvironment=\"{REGISTRY_ENV}={escaped}\"\n"
    )))
}
