use crate::feeder::Env;
use pg_worker_core::hosts::{HostEntry, HostRegistry};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

#[derive(Serialize, Deserialize)]
struct Request {
    root: PathBuf,
    stamp: PathBuf,
    head: String,
    sync: Option<PathBuf>,
    #[serde(default)]
    writer_records: Option<PathBuf>,
    /// The roster's `PATH` for the push worker: the agent resolves the train CLI on it, never on
    /// its own ambient PATH, because the push hook runs under the worker's environment.
    #[serde(default)]
    push_worker_path: Option<String>,
}

#[derive(Deserialize)]
struct BuildStamp {
    head: String,
    binaries: Vec<Binary>,
}

#[derive(Deserialize)]
struct Binary {
    path: PathBuf,
    sha256: String,
}

fn git(root: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let result = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .map_err(|_| "cannot run git")?;
    result
        .status
        .success()
        .then_some(result.stdout)
        .ok_or_else(|| format!("git {} failed", args[0]))
}

fn text(root: &Path, args: &[&str]) -> Result<String, String> {
    String::from_utf8(git(root, args)?)
        .map(|s| s.trim_end().into())
        .map_err(|_| "invalid git output".into())
}

fn valid_head(head: &str) -> bool {
    head.len() == 40
        && head
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn hash_file(path: &Path) -> Result<String, String> {
    let mut file = fs::File::open(path).map_err(|_| "installed binary is unavailable")?;
    let mut digest = Sha256::new();
    let mut chunk = [0; 32 * 1024];
    loop {
        let n = file
            .read(&mut chunk)
            .map_err(|_| "cannot read installed binary")?;
        if n == 0 {
            return Ok(format!("{:x}", digest.finalize()));
        }
        digest.update(&chunk[..n]);
    }
}

fn verify(request: &Request) -> Result<(), String> {
    let root = &request.root;
    let head = &request.head;
    if !valid_head(head)
        || text(root, &["symbolic-ref", "--quiet", "HEAD"])? != "refs/heads/main"
        || text(root, &["rev-parse", "HEAD"])? != *head
        || !text(root, &["status", "--porcelain=v1", "--untracked-files=no"])?.is_empty()
    {
        return Err("main checkout differs from the merged head".into());
    }
    let hooks = PathBuf::from(text(root, &["rev-parse", "--git-path", "hooks"])?);
    let hooks = if hooks.is_absolute() {
        hooks
    } else {
        root.join(hooks)
    };
    let scripts = text(
        root,
        &["ls-tree", "-r", "--name-only", head, "--", "tools/hooks/"],
    )?;
    if !scripts.lines().any(|path| path == "tools/hooks/pre-push") {
        return Err("merged tree has no pre-push hook".into());
    }
    for source in scripts.lines() {
        let name = source
            .strip_prefix("tools/hooks/")
            .ok_or("invalid hook path")?;
        let deployed =
            fs::read(hooks.join(name)).map_err(|_| format!("hook {name} is unavailable"))?;
        if deployed != git(root, &["show", &format!("{head}:{source}")])? {
            return Err(format!("hook {name} differs from the merged tree"));
        }
    }
    let data = fs::read(&request.stamp).map_err(|_| "build stamp is unavailable")?;
    let stamp: BuildStamp = serde_json::from_slice(&data).map_err(|_| "invalid build stamp")?;
    if stamp.head != *head || stamp.binaries.is_empty() {
        return Err("build stamp differs from the merged head or lists no binaries".into());
    }
    for binary in &stamp.binaries {
        if !binary.path.is_absolute() || hash_file(&binary.path)? != binary.sha256 {
            return Err("a stamped installed binary differs".into());
        }
    }
    verify_train_cli(&stamp, request.push_worker_path.as_deref())
}

/// The push hook needs `plangraph land-train check-chain`: the stamp must list the train CLI and
/// the push worker's configured PATH must resolve `plangraph` to exactly those bytes. A shadow
/// copy earlier on that PATH, or a CLI found only on the agent's ambient PATH, refuses.
fn verify_train_cli(stamp: &BuildStamp, worker_path: Option<&str>) -> Result<(), String> {
    let name = format!("plangraph{}", std::env::consts::EXE_SUFFIX);
    let worker_path = worker_path
        .filter(|path| !path.is_empty() && std::env::split_paths(path).all(|dir| dir.is_absolute()))
        .ok_or("push worker PATH is missing or not a list of absolute directories")?;
    let cli = stamp
        .binaries
        .iter()
        .find(|binary| {
            binary
                .path
                .file_name()
                .is_some_and(|file| file == name.as_str())
        })
        .ok_or("build stamp lists no plangraph train CLI")?;
    let resolved =
        crate::host_sync::resolve_on_path(&name, Some(std::ffi::OsStr::new(worker_path)))
            .ok_or("plangraph is not on the push worker PATH")?;
    if hash_file(&resolved)? != cli.sha256 {
        return Err(format!(
            "push worker PATH resolves plangraph to {} whose bytes the build stamp does not list",
            resolved.display()
        ));
    }
    Ok(())
}

pub(super) fn agent() -> Result<Value, String> {
    let request: Request = serde_json::from_reader(io::stdin().lock())
        .map_err(|_| "invalid host verification request")?;
    if !request.root.is_absolute() || !request.stamp.is_absolute() || !valid_head(&request.head) {
        return Err("invalid host checkout, stamp or merged head".into());
    }
    if let Some(executable) = &request.sync {
        if !executable.is_absolute() {
            return Err("landing sync executable must be absolute".into());
        }
        let result = Command::new(executable)
            .arg(&request.root)
            .arg(&request.head)
            .output()
            .map_err(|_| "cannot run host sync")?;
        if !result.status.success() {
            return Err("host sync failed".into());
        }
    }
    match verify(&request) {
        Ok(()) => {
            let writers = stop_writers(&request)?;
            Ok(json!({"verified": true, "head": request.head,
                      "checkout": request.head, "hooks": request.head, "build": request.head,
                      "writers": writers}))
        }
        Err(reason) => Ok(json!({"verified": false, "reason": reason})),
    }
}

fn stop_writers(request: &Request) -> Result<Value, String> {
    // `null` (no inventory configured) is not "no writers": settlement cannot call it stopped.
    let Some(list) = &request.writer_records else {
        return Ok(Value::Null);
    };
    if !list.is_absolute() {
        return Err("landing writer inventory must be an absolute path".into());
    }
    let records: Vec<PathBuf> = serde_json::from_slice(
        &fs::read(list).map_err(|_| "landing writer inventory is unavailable")?,
    )
    .map_err(|_| "invalid landing writer inventory")?;
    if records.len() > 100 || records.iter().any(|path| !path.is_absolute()) {
        return Err("landing writer inventory needs at most 100 absolute record paths".into());
    }
    if records.is_empty() {
        return Ok(json!([]));
    }
    let result = Command::new("pg-spawnd")
        .args(["writer-stop", &request.head])
        .args(records)
        .output()
        .map_err(|_| "cannot run guarded writer stop")?;
    if !result.status.success() {
        return Err("guarded writer stop failed".into());
    }
    serde_json::from_slice(&result.stdout).map_err(|_| "invalid writer stop report".into())
}

fn request(host: &HostEntry, local: bool, body: &Request) -> Result<Value, String> {
    let mut command = if local {
        let mut command =
            Command::new(std::env::current_exe().map_err(|_| "current executable unavailable")?);
        command.args(["landing", "host-agent"]);
        command
    } else {
        let route = host.ssh_route().ok_or("host has no SSH route")?;
        let mut command = Command::new("ssh");
        command.args([
            "-o",
            "BatchMode=yes",
            "-o",
            "ConnectTimeout=15",
            "--",
            &route,
            "plangraph",
            "landing",
            "host-agent",
        ]);
        command
    };
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|_| "cannot start landing host agent")?;
    let written = child
        .stdin
        .take()
        .ok_or("no host agent stdin")?
        .write_all(&serde_json::to_vec(body).map_err(|_| "cannot encode host request")?);
    let output = child
        .wait_with_output()
        .map_err(|_| "cannot wait for host agent")?;
    if written.is_err() || !output.status.success() {
        return Err("landing host agent failed".into());
    }
    serde_json::from_slice(&output.stdout).map_err(|_| "invalid host verification receipt".into())
}

fn converge(
    registry: &HostRegistry,
    repo: &str,
    head: &str,
    mut invoke: impl FnMut(&HostEntry, bool, &Request) -> Result<Value, String>,
) -> Result<Value, String> {
    let mut verified = Vec::new();
    let mut errors = Vec::new();
    for host in &registry.hosts {
        let Some(checkout) = host.repos.values().find(|entry| {
            let remote = entry.remote.trim_end_matches(".git");
            remote
                .rsplit_once(':')
                .or_else(|| remote.split_once("://"))
                .is_some_and(|(_, path)| path.eq_ignore_ascii_case(repo))
                || remote.ends_with(&format!("/{repo}"))
        }) else {
            continue;
        };
        let result = (|| {
            let stamp = host
                .env
                .get("PG_LANDING_BUILD_STAMP")
                .ok_or("build stamp is unspecified")?;
            // Without the configured worker PATH the agent would judge its own ambient one.
            let worker_path = host
                .env
                .get("PATH")
                .filter(|path| !path.is_empty())
                .ok_or("push worker PATH is unspecified")?;
            let mut body = Request {
                root: checkout.root.clone().into(),
                stamp: stamp.into(),
                head: head.into(),
                sync: None,
                writer_records: host.env.get("PG_LANDING_WRITER_RECORDS").map(PathBuf::from),
                push_worker_path: Some(worker_path.clone()),
            };
            let local = registry.self_host == host.id;
            let first = invoke(host, local, &body)?;
            let ok = |receipt: &Value| {
                receipt["verified"] == true
                    && ["head", "checkout", "hooks", "build"]
                        .iter()
                        .all(|field| receipt[*field] == head)
            };
            if ok(&first) {
                log_writers(&host.id, &first);
                return Ok((false, first["writers"].clone()));
            }
            let reason = first["reason"]
                .as_str()
                .unwrap_or("verification receipt differs");
            eprintln!("landing host {} lagging: {reason}", host.id);
            body.sync = Some(
                host.env
                    .get("PG_LANDING_SYNC_EXECUTABLE")
                    .ok_or("sync executable is unspecified")?
                    .into(),
            );
            let next = invoke(host, local, &body)?;
            log_writers(&host.id, &next);
            ok(&next)
                .then(|| (true, next["writers"].clone()))
                .ok_or_else(|| {
                    next["reason"]
                        .as_str()
                        .unwrap_or("host is still lagging")
                        .to_owned()
                })
        })();
        match result {
            Ok((synced, writers)) => verified.push(json!({"host": host.id, "head": head,
                "synced": synced, "checkout": head, "hooks": head, "build": head,
                "writers": writers})),
            Err(reason) => errors.push(format!("{}: {reason}", host.id)),
        }
    }
    if !errors.is_empty() {
        return Err(errors.join(", "));
    }
    if verified.len() != 3 {
        return Err(format!(
            "landing roster has {} verified repository hosts, expected three",
            verified.len()
        ));
    }
    Ok(json!({"verified": verified, "count": verified.len()}))
}

fn log_writers(host: &str, result: &Value) {
    if let Some(writers) = result["writers"].as_array().filter(|rows| !rows.is_empty()) {
        let stopped = writers
            .iter()
            .filter(|row| row["status"] == "stopped")
            .count();
        eprintln!(
            "landing host {host}: {stopped} writers stopped, {} kept",
            writers.len() - stopped
        );
    }
}

pub(super) fn run(env: &Env, args: &[String]) -> Result<Value, String> {
    let [repo, head] = args else {
        return Err("usage: plangraph landing verify-hosts OWNER/REPO MERGED_SHA".into());
    };
    if !valid_head(head) {
        return Err("landing verification requires an exact merged head".into());
    }
    let path = crate::site::config::resolve_hosts_path(&|k| {
        env.get(k).cloned().or_else(|| std::env::var(k).ok())
    })
    .ok_or("PG_LANDING_HOSTS required")?;
    let registry = HostRegistry::load(&path).map_err(|_| "cannot load landing host registry")?;
    converge(&registry, repo, head, request)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lagging_roster_host_is_synced_and_three_receipts_are_returned() {
        let mut registry = HostRegistry::from_json_str(include_str!(
            "../../../docs/schemas/examples/hosts.example.json"
        ))
        .unwrap();
        let checkout = registry.hosts[0].repos.clone();
        let lagging = registry.hosts[1].id.clone();
        registry.self_host = registry.hosts[0].id.clone();
        for host in &mut registry.hosts {
            host.repos = checkout.clone();
            host.env
                .insert("PG_LANDING_BUILD_STAMP".into(), "fixture-stamp".into());
            host.env
                .insert("PG_LANDING_SYNC_EXECUTABLE".into(), "fixture-sync".into());
            host.env
                .insert("PATH".into(), format!("/fixture/{}/bin:/usr/bin", host.id));
        }
        let head = "a".repeat(40);
        let mut syncs = Vec::new();
        let mut dispatch = Vec::new();
        let receipt = converge(&registry, "fleet/plangraph", &head, |host, local, req| {
            // Local and SSH dispatch carry the same configured worker PATH.
            assert_eq!(req.push_worker_path.as_deref(), host.env.get("PATH").map(String::as_str));
            dispatch.push((host.id.clone(), local));
            if host.id == lagging && req.sync.is_none() {
                return Ok(json!({"verified": false, "reason": "stale hooks"}));
            }
            if req.sync.is_some() {
                syncs.push(host.id.clone());
            }
            Ok(json!({"verified": true, "head": head, "checkout": head, "hooks":head, "build":head}))
        }).unwrap();
        assert_eq!(syncs, [lagging]);
        assert!(dispatch.iter().any(|(_, local)| *local));
        assert!(dispatch.iter().any(|(_, local)| !*local));
        assert_eq!(receipt["count"], 3);
        assert!(receipt["verified"].as_array().unwrap().iter().all(|host| {
            host["checkout"] == head && host["hooks"] == head && host["build"] == head
        }));

        // A host without a configured worker PATH is refused before any agent runs.
        registry.hosts[2].env.remove("PATH");
        let mut invoked = Vec::new();
        let refused = converge(&registry, "fleet/plangraph", &head, |host, _, _| {
            invoked.push(host.id.clone());
            Ok(json!({"verified": true, "head": head, "checkout": head, "hooks":head, "build":head}))
        })
        .unwrap_err();
        let missing = registry.hosts[2].id.clone();
        assert_eq!(
            refused,
            format!("{missing}: push worker PATH is unspecified")
        );
        assert!(!invoked.contains(&missing));
    }
}
