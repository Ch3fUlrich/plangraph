//! Open one revert pull request for a failed release under the fleet rollout lock.
use crate::{
    atomic,
    ci_watch::github::{Gh, Github},
};
use pg_worker_core::host_command;
use serde_json::Value;
use std::{
    fs,
    path::Path,
    process::Command,
    time::{Duration, Instant},
};

/// Reserve the request before calling GitHub so a lost response cannot cause another mutation.
pub(super) fn request_once(gh: &mut Gh, sha: &str, requested: &Path) -> Result<(), String> {
    if requested.try_exists().map_err(|e| e.to_string())? {
        return Ok(());
    }
    let associated = gh.pages(&format!("commits/{sha}/pulls?per_page=100"), None)?;
    let mut merged = Vec::new();
    for candidate in associated {
        let Some(number) = candidate["number"].as_u64() else {
            continue;
        };
        let pr = gh.value(&format!("pulls/{number}"))?;
        if pr["merge_commit_sha"] == sha
            && pr["merged"] == true
            && pr["base"]["ref"] == "main"
            && pr["base"]["repo"]["full_name"] == gh.repo
        {
            merged.push(pr);
        }
    }
    let mut matching = merged.iter();
    let pr = matching
        .next()
        .ok_or("no merged pull request owns the failed main revision")?;
    if matching.next().is_some() {
        return Err("more than one merged pull request owns the failed main revision".into());
    }
    let node = pr["node_id"]
        .as_str()
        .ok_or("merged pull request has no node ID")?;
    atomic::write(requested, b"requested; response pending").map_err(|e| e.to_string())?;
    let body =
        format!("Automatic host rollout failed for {sha}. A host restored the previous release.");
    let mut command = Command::new("gh");
    command.args([
            "api", "graphql",
            "-f", "query=mutation($id: ID!, $body: String!) { revertPullRequest(input: { pullRequestId: $id, body: $body }) { revertPullRequest { number } } }",
            "-f", &format!("id={node}"), "-f", &format!("body={body}"),
    ]);
    host_command::isolate_git(&mut command);
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut started = false;
    let output = match host_command::capture_until(
        &mut command,
        Some((deadline, deadline)),
        &mut started,
        false,
        Ok,
    ) {
        Ok(output) => output,
        Err(_) if !started => {
            fs::remove_file(requested)
                .map_err(|error| format!("clear unsubmitted revert: {error}"))?;
            return Err("could not start the revert request; retry on the next cycle".into());
        }
        Err(_) => return Err("cannot confirm the submitted revert request".into()),
    };
    let value: Value = serde_json::from_slice(&output.stdout)
        .map_err(|_| "revert request returned an unreadable response")?;
    let number = value["data"]["revertPullRequest"]["revertPullRequest"]["number"]
        .as_u64()
        .filter(|_| output.status.success())
        .ok_or("GitHub did not confirm the revert pull request")?;
    atomic::write(requested, format!("pull request #{number}\n").as_bytes())
        .map_err(|e| e.to_string())
}
