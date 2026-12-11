//! Requeue an acceptance from its exact native writer receipt.
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::{Seek, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Owner {
    run: String,
    head: String,
    host: String,
    session: String,
    cwd: PathBuf,
    round: u64,
}

impl Owner {
    /// Pin the ended local run that still owns this accepted head.
    pub(crate) fn from_record(record: &Value, head: &str) -> Option<Self> {
        if record["run_kind"] != "native-codex"
            || record["role"] != "implement"
            || record["final_head"] != head
            || record["overflow_remote"] == true
            || record["origin_receipt"] == true
            || !record["ended"].is_number()
            || !matches!(
                record["status"].as_str(),
                Some("completed" | "failed" | "cancelled")
            )
        {
            return None;
        }
        Some(Self {
            run: record["run_id"]
                .as_str()
                .filter(|id| pg_worker_core::run::record::valid_run_id(id))?
                .into(),
            head: head.into(),
            host: record["host"].as_str()?.into(),
            session: record["session_id"].as_str()?.into(),
            cwd: record["cwd"]
                .as_str()
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())?,
            round: record["resume_number"].as_u64().unwrap_or(0),
        })
    }

    /// Encode the owning spawner's existing idempotent recheck request.
    fn request(&self) -> Value {
        json!({"host": self.host, "session_id": self.session, "cwd": self.cwd,
            "final_head": self.head, "resume_number": self.round, "prompt": "", "recheck": true})
    }
}

#[derive(Serialize, Deserialize)]
struct Work {
    owner: Owner,
    policy: String,
    queued_at: i64,
    submitted: bool,
}

/// Queue the exact head once for the effective policy and use the existing native recheck route.
pub(crate) fn queue(state: &Path, owner: &Owner, policy: &str, now: i64) -> Result<(), String> {
    queue_with(state, owner, policy, now, submit)
}

/// Preserve the request before contacting the worker and retry the same pins after a lost reply.
fn queue_with(
    state: &Path,
    owner: &Owner,
    policy: &str,
    now: i64,
    submit: impl FnOnce(&Path, &Owner) -> Result<(), String>,
) -> Result<(), String> {
    if !super::chain::full_sha(&owner.head) {
        return Err("reseat needs an exact accepted head".into());
    }
    let queue = state.join("landing/reseat");
    pg_worker_core::run::record_io::ensure_private_dir(&queue)
        .map_err(|error| error.to_string())?;
    let binding = serde_json::to_vec(&(&owner.run, &owner.head, policy))
        .map_err(|error| error.to_string())?;
    let path = queue.join(format!("{:x}.json", Sha256::digest(binding)));
    let _lock = crate::atomic::lock(&path).map_err(|error| error.to_string())?;
    crate::atomic::regular(&path).map_err(|error| error.to_string())?;
    let mut work = match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice::<Work>(&bytes).map_err(|error| error.to_string())?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let work = Work {
                owner: owner.clone(),
                policy: policy.into(),
                queued_at: now,
                submitted: false,
            };
            save(&path, &work)?;
            work
        }
        Err(error) => return Err(error.to_string()),
    };
    if work.owner.head != owner.head || work.owner.run != owner.run || work.policy != policy {
        return Err("existing re-seat request does not match the acceptance".into());
    }
    if !work.submitted {
        submit(state, &work.owner)?;
        work.submitted = true;
        save(&path, &work)?;
    }
    Ok(())
}

/// Invoke the native recheck acknowledgement protocol with the exact persisted pins.
fn submit(state: &Path, owner: &Owner) -> Result<(), String> {
    let mut input = tempfile::tempfile().map_err(|error| error.to_string())?;
    serde_json::to_writer(&mut input, &owner.request()).map_err(|error| error.to_string())?;
    input
        .flush()
        .and_then(|()| input.rewind())
        .map_err(|error| error.to_string())?;
    let mut command = Command::new("pg-spawnd");
    command
        .args(["resume-local", &owner.run, "--state"])
        .arg(state)
        .stdin(Stdio::from(input));
    let start = Instant::now();
    pg_worker_core::host_command::capture_until(
        &mut command,
        Some((
            start + Duration::from_secs(5),
            start + Duration::from_secs(10),
        )),
        &mut false,
        false,
        |output| {
            if !output.status.success() {
                return Err(std::io::Error::other(
                    "native recheck acknowledgement unavailable",
                ));
            }
            let ack: Value = serde_json::from_slice(&output.stdout)?;
            if ack["ok"] != true
                || ack["run_id"] != owner.run
                || ack["resume_number"] != owner.round.saturating_add(1)
            {
                let reason = ack["error"]
                    .as_str()
                    .unwrap_or("invalid native recheck acknowledgement");
                return Err(std::io::Error::other(reason));
            }
            Ok(())
        },
    )
    .map_err(|error| error.to_string())
}

/// Write the recheck evidence under the caller's queue lock.
fn save(path: &Path, work: &Work) -> Result<(), String> {
    let bytes = serde_json::to_vec(work).map_err(|error| error.to_string())?;
    pg_worker_core::run::record_io::atomic_write_private(path, &bytes)
        .map_err(|error| error.to_string())
}

#[cfg(test)]
#[path = "reseat_tests.rs"]
mod tests;
