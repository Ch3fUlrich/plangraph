//! `land-train require-full-stamp`: the landing check that reads the full host-suite stamp of the train head.
//! The required suites come from the tracked policy at the head and the registry from the environment;
//! neither is an argument, so a receipt cannot bring its own trust anchors.
use pg_worker_core::{
    fast_check_stamp::full::{self, Expected},
    hosts::HostRegistry,
};
use std::collections::BTreeMap;
use std::path::Path;

const USAGE: &str = "usage: land-train require-full-stamp --repo DIR --repo-id ID --head SHA --host H --run-id R --job-id J --sha256 D";

pub(super) fn run_cli(flags: &BTreeMap<String, String>) -> Result<Vec<String>, String> {
    let need = |key: &str| {
        flags
            .get(key)
            .map(String::as_str)
            .ok_or_else(|| format!("{USAGE}\nmissing --{key}"))
    };
    let registry_path = std::env::var(full::REGISTRY_ENV)
        .map_err(|_| format!("{} must name the host registry", full::REGISTRY_ENV))?;
    let registry = HostRegistry::load(Path::new(&registry_path))
        .map_err(|error| format!("{registry_path}: {error}"))?;
    let expected = Expected {
        repo_id: need("repo-id")?,
        head: need("head")?,
        host: need("host")?,
        run_id: need("run-id")?,
        job_id: need("job-id")?,
        sha256: need("sha256")?,
        now: chrono::Utc::now().timestamp(),
    };
    let stamp = full::verify(Path::new(need("repo")?), &registry, &expected)
        .map_err(|error| format!("full host-suite stamp refused: {error}"))?;
    Ok(vec![format!(
        "full host-suite stamp verified for {} on {} (run {}, job {})",
        stamp.head, stamp.host, stamp.run_id, stamp.job_id
    )])
}
