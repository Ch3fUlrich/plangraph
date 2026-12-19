//! Durable requests for an exact accepted head that stopped counting under a seat policy.
use super::accept::AcceptGate;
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
    submit: impl FnOnce(T, &mut dyn FnMut() -> Result<(), String>) -> Result<i32, String>,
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
    let result = submit(prepared, &mut || {
        if ticket.status == QueueState::Queued {
            ticket.status = QueueState::Submitting;
            write(path, &ticket)?;
        }
        Ok(())
    });
    match result {
        Ok(exit) => ticket.status = QueueState::Submitted { exit },
        Err(error) => {
            if error.starts_with("refused: base_stale: ")
                || pg_worker_core::review_split::dispatch_prelaunch(&error)
            {
                // Both refusals prove that the request did not launch a seat.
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
    let gate = AcceptGate::configured(accept_dir.to_owned(), single)?;
    let path = ticket_path(home, &repository, &head, &gate);
    let state = dispatch(
        &path,
        |ticket| {
            if ticket.head != head || !ticket.repository.eq_ignore_ascii_case(&repository) {
                return Err("review queue ticket does not bind this repository and head".into());
            }
            let (rows, blind) = crate::oversight::landing_waiting(
                home,
                &repo,
                chrono::Utc::now().timestamp(),
                Some(accept_dir),
                single,
            )?;
            still_needs_review(&rows, &head, blind.as_deref())?;
            let base = git::out(&repo, &["merge-base", "refs/remotes/origin/main", &head])?;
            Ok(review_args(home, repo, &head, base, accept_dir))
        },
        |args, reserve| review::execute_counted(&args, reserve),
    )?;
    Ok(vec![
        serde_json::json!({"head":head, "review_queue":state}).to_string()
    ])
}

/// Count the fresh review in the same answer directory that observed the missing review.
fn review_args(
    home: &Path,
    repo: PathBuf,
    head: &str,
    base: String,
    accept_dir: &Path,
) -> ReviewArgs {
    ReviewArgs {
        repo,
        head: head.to_owned(),
        base,
        previous_head: None,
        item: None,
        items: Vec::new(),
        excluded_families: Vec::new(),
        focus: None,
        approval: Some(accept_dir.join(format!("approval-{head}.txt"))),
        state: Some(home.join(".local/state/plangraph")),
        wait_s: review::DEFAULT_WAIT_SECONDS,
        no_fetch: false,
        dry_run: false,
        seats: true,
        writer_checkout: false,
    }
}

/// A missing row proves nothing when the forge could only classify part of the inventory.
fn still_needs_review(rows: &[Waiting], head: &str, blind: Option<&str>) -> Result<(), String> {
    if rows.iter().any(|row| {
        row.head == head && matches!(row.status, Status::ReviewUncounted) && row.recheck.is_none()
    }) {
        return Ok(());
    }
    if let Some(reason) = blind.filter(|_| !rows.iter().any(|row| row.head == head)) {
        return Err(format!(
            "review queue: landing observation incomplete: {reason}"
        ));
    }
    Err("review queue: the head no longer needs this review".into())
}

#[cfg(test)]
#[path = "review_retry_tests.rs"]
mod tests;
