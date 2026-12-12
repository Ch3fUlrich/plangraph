//! Durable requests for an exact accepted head that stopped counting under a seat policy.
use super::accept::{AcceptGate, DEFAULT_SINGLE_SEAT};
use super::waiting::{Status, Waiting};
use super::{chain, git};
use crate::atomic;
use crate::review::{self, ReviewArgs};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum QueueState {
    Queued,
    Submitting,
    Submitted { exit: i32 },
}

#[derive(Serialize, Deserialize)]
struct Ticket {
    repository: String,
    head: String,
    accepted_at: i64,
    requested_at: i64,
    status: QueueState,
}

/// Key a work item by repository, exact head and the counting policy that invalidated it.
fn ticket_path(home: &Path, repository: &str, head: &str, gate: &AcceptGate) -> PathBuf {
    let key = Sha256::digest(format!(
        "{}\n{head}\n{}",
        repository.to_ascii_lowercase(),
        gate.policy_key()
    ));
    home.join(".local/state/plangraph/landing/review-queue")
        .join(format!("{key:x}.json"))
}

/// Store one pending review request even when the original acceptance is young.
pub(crate) fn enqueue(
    home: &Path,
    repository: &str,
    gate: &AcceptGate,
    row: &Waiting,
    now: i64,
) -> Result<PathBuf, String> {
    if !chain::full_sha(&row.head) || !matches!(row.status, Status::ReviewUncounted) {
        return Err("review queue requires an exact, uncounted accepted head".into());
    }
    let path = ticket_path(home, repository, &row.head, gate);
    let directory = path.parent().ok_or("review queue directory unavailable")?;
    fs::create_dir_all(directory).map_err(|error| error.to_string())?;
    let _lock = atomic::try_lock(&path).map_err(|error| error.to_string())?;
    atomic::regular(&path).map_err(|error| error.to_string())?;
    if !path.is_file() {
        write(
            &path,
            &Ticket {
                repository: repository.to_ascii_lowercase(),
                head: row.head.clone(),
                accepted_at: row.accepted_at,
                requested_at: now,
                status: QueueState::Queued,
            },
        )?;
    }
    Ok(path)
}

/// Open a queued request without following symlinks.
fn read(path: &Path) -> Result<Ticket, String> {
    atomic::regular(path).map_err(|error| error.to_string())?;
    let bytes = fs::read(path).map_err(|error| format!("review queue: {error}"))?;
    serde_json::from_slice(&bytes).map_err(|error| format!("review queue: {error}"))
}

/// Persist a transition while holding the ticket lock.
fn write(path: &Path, ticket: &Ticket) -> Result<(), String> {
    let bytes = serde_json::to_vec(ticket).map_err(|error| error.to_string())?;
    atomic::write(path, &bytes).map_err(|error| error.to_string())
}

/// Reserve submission before launching so an unknown response cannot duplicate a seat.
fn dispatch<T>(
    path: &Path,
    prepare: impl FnOnce(&Ticket) -> Result<T, String>,
    submit: impl FnOnce(T) -> Result<i32, String>,
) -> Result<QueueState, String> {
    let _lock = atomic::try_lock(path).map_err(|error| error.to_string())?;
    let mut ticket = read(path)?;
    match ticket.status {
        QueueState::Submitted { .. } => return Ok(ticket.status),
        QueueState::Submitting => {
            return Err("review queue: prior submission outcome is unknown".into())
        }
        QueueState::Queued => (),
    }
    let prepared = prepare(&ticket)?;
    ticket.status = QueueState::Submitting;
    write(path, &ticket)?;
    match submit(prepared) {
        Ok(exit) => ticket.status = QueueState::Submitted { exit },
        Err(error) => {
            if error.starts_with("refused: base_stale: ") {
                // The standard review entry point performs this guard before any seat launch.
                ticket.status = QueueState::Queued;
                write(path, &ticket)?;
            }
            return Err(error);
        }
    }
    write(path, &ticket)?;
    Ok(ticket.status)
}

/// Start a pending request through the standard scoped review command and its freshness checks.
pub(super) fn run(
    home: &Path,
    repo: PathBuf,
    head: String,
    accept_dir: &Path,
    single: Option<&str>,
) -> Result<Vec<String>, String> {
    if !chain::full_sha(&head) {
        return Err("review queue requires a full head SHA".into());
    }
    let origin = git::out(&repo, &["remote", "get-url", "origin"])?;
    let repository = crate::ci_watch::github::repository(&origin)?;
    let gate = AcceptGate::new(accept_dir.to_owned(), single.unwrap_or(DEFAULT_SINGLE_SEAT));
    let path = ticket_path(home, &repository, &head, &gate);
    let state = dispatch(
        &path,
        |ticket| {
            if ticket.head != head || !ticket.repository.eq_ignore_ascii_case(&repository) {
                return Err("review queue ticket does not bind this repository and head".into());
            }
            let rows = crate::oversight::landing_waiting(
                home,
                &repo,
                chrono::Utc::now().timestamp(),
                Some(accept_dir),
                single,
            )?;
            if !rows.iter().any(|row| {
                row.head == head
                    && matches!(row.status, Status::ReviewUncounted)
                    && row.recheck.is_none()
            }) {
                return Err("review queue: the head no longer needs this review".into());
            }
            let base = git::out(&repo, &["merge-base", "refs/remotes/origin/main", &head])?;
            Ok(ReviewArgs {
                repo,
                head: head.clone(),
                base,
                item: None,
                items: Vec::new(),
                excluded_families: Vec::new(),
                focus: None,
                approval: None,
                state: Some(home.join(".local/state/plangraph")),
                wait_s: 0,
                no_fetch: false,
                dry_run: false,
                seats: true,
            })
        },
        |args| review::execute(&args),
    )?;
    Ok(vec![
        serde_json::json!({"head":head, "review_queue":state}).to_string()
    ])
}

#[cfg(test)]
#[path = "review_retry_tests.rs"]
mod tests;
