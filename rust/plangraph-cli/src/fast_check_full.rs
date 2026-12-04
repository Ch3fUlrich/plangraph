use super::Result;
use pg_worker_core::{
    fast_check_stamp::full::{self, Expected},
    hosts::HostRegistry,
};
use std::{collections::BTreeMap, path::Path};

pub(super) fn run(action: &str, args: &[String]) -> Result<()> {
    let (pairs, remainder) = args.as_chunks::<2>();
    let mut options = BTreeMap::new();
    for pair in pairs {
        if options.insert(pair[0].as_str(), pair[1].as_str()).is_some() {
            return Err(format!("repeated argument {}", pair[0]));
        }
    }
    if let [flag] = remainder {
        return Err(format!("{flag} requires a value"));
    }
    let mut take = |flag: &str| {
        options
            .remove(flag)
            .ok_or_else(|| format!("{action} requires {flag}"))
    };
    let expected = Expected {
        repo_id: take("--repo")?,
        head: take("--head")?,
        host: take("--host")?,
        run_id: take("--run-id")?,
        job_id: take("--job-id")?,
        sha256: take("--sha256")?,
        now: chrono::Utc::now().timestamp(),
    };
    // The registry is site configuration named by the environment, never by the caller's arguments.
    let registry_path = std::env::var(full::REGISTRY_ENV)
        .map_err(|_| format!("{} must name the host registry", full::REGISTRY_ENV))?;
    let report_path = if action == "--record-full" {
        Some(take("--receipt")?)
    } else {
        None
    };
    if let Some(flag) = options.keys().next() {
        return Err(format!("unexpected argument {flag}"));
    }
    let registry = HostRegistry::load(Path::new(&registry_path))
        .map_err(|error| format!("{registry_path}: {error}"))?;
    let repo = Path::new(".");
    if let Some(report) = report_path {
        let path = full::publish(repo, &registry, &expected, Path::new(report))?;
        println!("{}", path.display());
    } else {
        let verified = full::verify(repo, &registry, &expected)?;
        println!(
            "{}",
            serde_json::json!({
                "status": "verified",
                "head": verified.head,
                "tree": verified.tree,
                "host": verified.host,
                "run_id": verified.run_id,
                "job_id": verified.job_id,
                "finished_at": verified.finished_at,
                "expires_at": verified.expires_at,
            })
        );
    }
    Ok(())
}
