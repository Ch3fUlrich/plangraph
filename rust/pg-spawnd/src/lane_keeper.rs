//! Keeper's open-lane read of an item: the branches the Keeper host sees for a key, which
//! another host may have pushed before this checkout fetched them.

use crate::lane_guard::{refuse_held, Lane, Refusal};
use serde_json::Value;
use std::{
    fs,
    io::Write,
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// Reads `show` for an item key from the Keeper.
type Fetch = Box<dyn Fn(&str) -> Result<Value, String> + Send + Sync>;

/// The open lanes of `show`'s `work_exists.lanes`; any malformed value leaves the key unknown.
fn lanes_of(key: &str, show: &Value) -> Result<Vec<Lane>, String> {
    let lanes = &show["work_exists"]["lanes"];
    let Some(names) = lanes.as_array() else {
        return Err(format!("keeper lanes of {key} unknown"));
    };
    names
        .iter()
        .map(|value| {
            let name = value
                .as_str()
                .filter(|name| !name.trim().is_empty() && !name.chars().any(char::is_control))
                .ok_or_else(|| format!("keeper returned an invalid lane for {key}"))?;
            Ok(Lane {
                name: name.to_owned(),
                keys: vec![key.to_owned()],
                source: "keeper",
            })
        })
        .collect()
}

/// Confirm every key against Keeper and return whether an override was needed.
pub fn admit(
    keys: &[String],
    repo: Option<&Path>,
    override_reason: Option<&str>,
) -> Result<bool, Refusal> {
    if keys.is_empty() {
        return Ok(false);
    }
    let Some(fetch) = from_env() else {
        eprintln!("lane guard: local-only (PG_URL unset)");
        return Ok(false);
    };
    let own = repo.and_then(current_branch);
    match lanes(&fetch, keys, own.as_deref()) {
        Err(refusal) if override_reason.is_some_and(|reason| !reason.trim().is_empty()) => {
            eprintln!("lane guard: overridden {}", refusal.message);
            Ok(true)
        }
        result => result.map(|()| false),
    }
}

/// Only the branch checked out in the launch repository is the writer's own lane.
fn current_branch(repo: &Path) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["symbolic-ref", "--quiet", "--short", "HEAD"])
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Refuse a remotely held key or an unknown Keeper answer before admitting the request.
fn lanes(fetch: &Fetch, keys: &[String], own: Option<&str>) -> Result<(), Refusal> {
    for key in keys {
        let remote = fetch(key)
            .and_then(|response| lanes_of(key, &response))
            .map_err(|error| Refusal {
                code: "keeper_lanes_unknown",
                message: format!("keeper_lanes_unknown: {key}: {error}"),
            })?;
        let other: Vec<_> = remote
            .into_iter()
            .filter(|lane| {
                let name = lane.name.strip_prefix("refs/heads/").unwrap_or(&lane.name);
                own != Some(name)
            })
            .collect();
        refuse_held(std::slice::from_ref(key), &other)?;
    }
    Ok(())
}

/// An unset PG_URL selects local-only admission. Incomplete configuration is an unknown answer.
fn from_env() -> Option<Fetch> {
    let url = std::env::var_os("PG_URL")?;
    let token_file = std::env::var_os("PG_TOKEN_FILE");
    // Leave time for local admission and process overhead within the caller's 60-second limit.
    let deadline = Instant::now() + Duration::from_secs(45);
    Some(Box::new(move |key| {
        let url = url
            .to_str()
            .filter(|url| !url.is_empty())
            .ok_or("invalid PG_URL")?;
        let token_file = token_file.as_deref().ok_or("PG_TOKEN_FILE is required")?;
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining < Duration::from_millis(1) {
            return Err("keeper lane admission deadline reached".into());
        }
        show(url, token_file, key, remaining.min(Duration::from_secs(15)))
    }))
}

/// Read the existing show endpoint with the authorization header carried on stdin.
fn show(
    url: &str,
    token_file: &std::ffi::OsStr,
    key: &str,
    timeout: Duration,
) -> Result<Value, String> {
    let token = fs::read_to_string(token_file).map_err(|_| "keeper token file unreadable")?;
    let token = token.trim();
    if token.is_empty()
        || !token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.=+/".contains(&b))
    {
        return Err("invalid keeper token".into());
    }
    let mut child = Command::new("curl")
        .args([
            "-q",
            "--silent",
            "--fail",
            "--max-time",
            &format!("{:.3}", timeout.as_secs_f64()),
            "--proto",
            "=http,https",
            "--globoff",
            "--config",
            "-",
            "--get",
            "--data-urlencode",
        ])
        .arg(format!("key={key}"))
        .args(["--data-urlencode", "fmt=json"])
        .arg("--")
        .arg(format!("{}/v1/show", url.trim_end_matches('/')))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "cannot execute curl")?;
    child
        .stdin
        .take()
        .ok_or("curl stdin unavailable")?
        .write_all(format!("header = \"Authorization: Bearer {token}\"\n").as_bytes())
        .map_err(|_| "keeper request failed")?;
    let out = child
        .wait_with_output()
        .map_err(|_| "keeper request failed")?;
    if !out.status.success() {
        return Err(format!("keeper unreachable for {key}"));
    }
    serde_json::from_slice(&out.stdout).map_err(|_| "keeper returned invalid JSON".into())
}
