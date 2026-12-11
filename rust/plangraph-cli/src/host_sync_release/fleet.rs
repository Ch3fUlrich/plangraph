//! Read the installed host-sync release on every checkout registered for this repository.
use crate::deploy_manifest::stamp::object_id;
use pg_worker_core::{host_command, hosts::HostRegistry};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    path::Path,
    process::Command,
    time::{Duration, Instant},
};

/// Print the fleet readback, preserving unavailable hosts as null entries.
pub(in crate::host_sync) fn run(args: &[OsString]) -> i32 {
    let [path] = args else {
        eprintln!("usage: host-sync --release-receipts REGISTRY");
        return 2;
    };
    let registry = match HostRegistry::load(Path::new(path)) {
        Ok(registry) => registry,
        Err(error) => {
            eprintln!("release host registry: {error}");
            return 1;
        }
    };
    let gathered = collect(&registry, Instant::now() + Duration::from_secs(12));
    println!("{}", json!(gathered));
    0
}

/// Read each registered checkout through the same host-sync verification command.
fn collect(registry: &HostRegistry, deadline: Instant) -> BTreeMap<&str, Option<Value>> {
    let local_id = registry
        .resolve(&registry.self_host)
        .map(|host| host.id.as_str());
    registry
        .hosts
        .iter()
        .filter_map(|host| {
            let root = &host.repos.get("plangraph")?.root;
            let report = (|| {
                let mut command = if local_id == Some(host.id.as_str()) {
                    let mut local = Command::new(std::env::current_exe().ok()?);
                    local.args(["host-sync", "--check-release", root, "--current"]);
                    local
                } else {
                    let mut remote = host_command::ssh(&host.ssh_route()?).ok()?;
                    if let Some(distro) = &host.wsl_distro {
                        // Windows SSH joins argv, so only a plain checkout path can cross it.
                        if !root
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"/_.-".contains(&b))
                        {
                            return None;
                        }
                        remote.args(
                            host_command::wsl_exec(
                                distro,
                                host.env.get("PATH").map(String::as_str),
                            )
                            .ok()?,
                        );
                        remote.args([
                            "plangraph",
                            "host-sync",
                            "--check-release",
                            root,
                            "--current",
                        ]);
                    } else {
                        let quoted = format!("'{}'", root.replace('\'', "'\\''"));
                        remote.args([
                            "plangraph",
                            "host-sync",
                            "--check-release",
                            &quoted,
                            "--current",
                        ]);
                    }
                    remote
                };
                let bytes = host_command::output_before(
                    &mut command,
                    Duration::from_secs(4),
                    Some(deadline),
                )
                .ok()?;
                let result: Value = serde_json::from_slice(&bytes).ok()?;
                let build = result["build_head"].as_str().filter(|sha| object_id(sha))?;
                // Older hosts only attest the build. A bare checkout advance never attests a new revision.
                let revision = match result.get("activated_head") {
                    Some(head) => head.as_str().filter(|sha| object_id(sha))?,
                    None => build,
                };
                let binaries = result["binaries"]
                    .as_object()
                    .filter(|binaries| !binaries.is_empty())?;
                if result["status"] != "current"
                    || result["schema"] != 1
                    || !binaries.values().all(|digest| {
                        digest
                            .as_str()
                            .is_some_and(|digest| digest.len() == 64 && object_id(digest))
                    })
                {
                    return None;
                }
                Some(json!({"revision": revision, "binaries": binaries}))
            })();
            Some((host.id.as_str(), report))
        })
        .collect()
}
