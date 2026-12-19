//! Test-only ports for the native writer supervisor.
use super::Host;
use serde_json::Value;

use std::{cell::RefCell, collections::VecDeque};

type DiskSamples = VecDeque<(bool, u64)>;

thread_local! {
    static TURN: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
    static REVIEW: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
    static DISK: RefCell<Option<DiskSamples>> = const { RefCell::new(None) };
    static DISK_LOCK_RECORD: RefCell<Option<std::path::PathBuf>> = const { RefCell::new(None) };
}

pub(super) fn install(turn: Option<Vec<String>>, review: Option<Vec<String>>) {
    TURN.with(|slot| *slot.borrow_mut() = turn);
    REVIEW.with(|slot| *slot.borrow_mut() = review);
    DISK.with(|slot| *slot.borrow_mut() = None);
    DISK_LOCK_RECORD.with(|slot| *slot.borrow_mut() = None);
}

pub(super) fn turn() -> Option<Vec<String>> {
    TURN.with(|slot| slot.borrow().clone())
}

/// Install ordered disk samples for a test that exercises real worktree admission.
pub(super) fn disk_samples(samples: impl IntoIterator<Item = (bool, u64)>) {
    DISK.with(|slot| *slot.borrow_mut() = Some(samples.into_iter().collect()));
}

/// Require the worktree admission lock when the fixture reaches its second disk check.
pub(super) fn check_disk_lock(record: Option<std::path::PathBuf>) {
    DISK_LOCK_RECORD.with(|slot| *slot.borrow_mut() = record);
}

/// Take one disk sample and assert which side of worktree creation consumed it.
pub(super) fn disk_sample(created: bool) -> Option<u64> {
    if created {
        DISK_LOCK_RECORD.with(|slot| {
            if let Some(record) = slot.borrow().as_ref() {
                assert!(matches!(crate::writer_control::mutation_guard(record),
                    Err(error) if error == "writer control is checking the worktree"));
            }
        });
    }
    DISK.with(|slot| {
        slot.borrow_mut().as_mut().map(|samples| {
            samples.pop_front().map_or(50, |(expected, gib)| {
                assert_eq!(
                    created, expected,
                    "disk sample checked on the wrong side of creation"
                );
                gib
            })
        })
    })
}

/// Return the number of fixture samples that the writer has yet to read.
pub(super) fn disk_samples_remaining() -> Option<usize> {
    DISK.with(|slot| slot.borrow().as_ref().map(VecDeque::len))
}

pub(super) fn review() -> Option<Vec<String>> {
    REVIEW.with(|slot| slot.borrow().clone())
}

pub(super) fn run_turn_stand_in(
    host: &Host,
    argv: &[String],
    session: Option<&str>,
) -> Result<String, String> {
    let mut command = host.command(&argv[0]);
    command
        .args(&argv[1..])
        .current_dir(&host.cwd)
        .env("PLANGRAPH_STAND_IN_SESSION", session.unwrap_or(""));
    let output = command.output().map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(format!("turn stand-in failed ({})", output.status));
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .rev()
        .find_map(|line| line.trim().strip_prefix("SESSION: ").map(str::to_owned))
        .ok_or_else(|| "turn stand-in printed no SESSION line".into())
}

pub(super) fn run_review_stand_in(
    host: &Host,
    argv: &[String],
    head: &str,
) -> Result<Value, String> {
    let mut command = host.command(&argv[0]);
    command
        .args(&argv[1..])
        .current_dir(&host.cwd)
        .env("PLANGRAPH_STAND_IN_REVIEW_HEAD", head);
    let output = command.output().map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(format!("review stand-in failed ({})", output.status));
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .rev()
        .find_map(|line| serde_json::from_str::<Value>(line.trim()).ok())
        .ok_or_else(|| "review stand-in printed no JSON".into())
}
