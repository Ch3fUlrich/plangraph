//! The scheduled `pg-merge-close` units: a pass whose keeper index refresh is still running ends
//! as its own state, counted in a streak the next run continues; repeated waits warn.
//!
//! The streak lives in one private file (`{"pending":N,"at":EPOCH}`). Missing or unreadable
//! means zero. It is committed right after the first refresh outcome, before any page is read:
//! a run killed earlier neither counts nor resets. Any outcome that is not pending resets it.
//! Both scheduled runs take the lock beside the file (`<state file name>.lock`) for the whole
//! pass. A continuation waits for the previous writer before reading the pending streak.
use crate::feeder::Env;
use crate::merge_close::{
    refresh_wait, scheduled_pass, Pass, Refresh, ScheduleTiming, CONTINUE_WINDOW_SECS, PASS_BUDGET,
    PENDING_LIMIT, SCHEDULED_REFRESH_WAIT,
};
use pg_worker_core::lockfile::{self, LockGuard};
use serde_json::json;
use std::cell::Cell;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

// Allow the previous scheduled service its full 420 s start timeout.
const CONTINUATION_LOCK_WAIT: Duration = Duration::from_secs(420);

/// The pending count and the epoch second of the pass that last ended pending.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Streak {
    pub pending: u32,
    pub at: u64,
}

pub fn read_streak(path: &Path) -> Streak {
    let parsed = std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok());
    let Some(value) = parsed else {
        return Streak::default();
    };
    Streak {
        pending: value["pending"].as_u64().unwrap_or(0).min(u32::MAX.into()) as u32,
        at: value["at"].as_u64().unwrap_or(0),
    }
}

fn write_streak(path: &Path, streak: Streak) -> Result<(), String> {
    let text = json!({"pending": streak.pending, "at": streak.at}).to_string();
    pg_worker_core::run::record_io::atomic_write_private(path, text.as_bytes())
        .map_err(|err| format!("write merge-close state {}: {err}", path.display()))
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The lock file beside the state: `<state file name>.lock`, never the state file itself, whose
/// inode a streak write replaces. A path with no file name (`""`, `/`, `..`) has none.
pub fn lock_path(state: &Path) -> Option<std::path::PathBuf> {
    let mut name = state.file_name()?.to_owned();
    name.push(".lock");
    Some(state.with_file_name(name))
}

/// Take the state lock, waiting only for a continuation with a pending pass to check.
fn lock_runs(state: &Path, continue_only: bool) -> Result<Option<LockGuard>, String> {
    let lock =
        lock_path(state).ok_or_else(|| format!("--state {} names no file", state.display()))?;
    if let Some(parent) = state.parent().filter(|p| !p.as_os_str().is_empty()) {
        pg_worker_core::run::record_io::ensure_private_dir(parent)
            .map_err(|err| format!("create merge-close state dir {}: {err}", parent.display()))?;
    }
    let acquired = lockfile::try_lock(&lock)
        .map_err(|err| format!("lock merge-close state {}: {err}", state.display()))?;
    if acquired.is_some() || !continue_only {
        return Ok(acquired);
    }
    let seconds = CONTINUATION_LOCK_WAIT.as_secs();
    println!("merge_close_waiting\tanother scheduled run holds the state\t{seconds}s");
    lockfile::lock_for(&lock, CONTINUATION_LOCK_WAIT)
        .map(Some)
        .map_err(|err| {
            format!(
                "wait up to {seconds}s for merge-close state {}: {err}",
                state.display()
            )
        })
}

/// One scheduled run; returns the exit status. `continue_only` (the continuation timer) does
/// nothing unless a pending pass left a scan that can still be read inside the index age.
pub fn run_unit(env: &Env, state: &Path, continue_only: bool, project: Option<&str>) -> i32 {
    // Read the streak under the lock so it reflects the previous writer's final outcome.
    let _lock = match lock_runs(state, continue_only) {
        Ok(Some(lock)) => lock,
        Ok(None) => {
            println!("merge_close_busy\tanother scheduled run holds the state");
            return 0;
        }
        Err(reason) => {
            eprintln!("merge-close: {reason}");
            return 1;
        }
    };
    let streak = read_streak(state);
    let started = now_secs();
    if continue_only
        && (streak.pending == 0 || started.saturating_sub(streak.at) > CONTINUE_WINDOW_SECS)
    {
        return 0;
    }
    let wait = match refresh_wait(env, SCHEDULED_REFRESH_WAIT) {
        Ok(wait) => wait,
        Err(reason) => {
            eprintln!("merge-close: {reason}");
            return 1;
        }
    };
    let mut timing = ScheduleTiming::new(wait, PASS_BUDGET);
    if streak.pending > 0 {
        timing = timing.resuming();
    }
    let committed = Cell::new(false);
    let count = Cell::new(0u32);
    let mut on_refresh = |refresh: &Refresh| -> Result<(), String> {
        committed.set(true);
        if *refresh == Refresh::Ready {
            println!(
                "refresh_ready\tstep=close\twait_budget_seconds={}",
                wait.as_secs()
            );
        }
        match refresh {
            Refresh::Ready if streak.pending > 0 => write_streak(state, Streak::default()),
            Refresh::Ready => Ok(()),
            Refresh::Pending { .. } => {
                count.set(streak.pending.saturating_add(1));
                write_streak(
                    state,
                    Streak {
                        pending: count.get(),
                        at: started,
                    },
                )
            }
        }
    };
    let result = scheduled_pass(env, true, project, false, timing, &mut on_refresh);
    if !committed.get() && streak.pending > 0 {
        // The refresh itself failed: not pending, so the streak starts over.
        if let Err(reason) = write_streak(state, Streak::default()) {
            eprintln!("merge-close: {reason}");
        }
    }
    match result {
        Ok(Pass::Done(done)) => {
            print!("{}", done.text);
            0
        }
        Ok(Pass::Pending { waited_secs }) => {
            let pending = count.get();
            println!(
                "refresh_pending\t{waited_secs}\t{pending}/{PENDING_LIMIT}\tstep=refresh\twait_budget_seconds={}",
                wait.as_secs()
            );
            if pending >= PENDING_LIMIT {
                eprintln!("merge-close: merge index refresh pending in {pending} runs in a row");
            }
            0
        }
        Err(reason) => {
            let step = if committed.get() { "close" } else { "refresh" };
            eprintln!(
                "merge-close: {reason} pass_step={step} wait_budget_seconds={}",
                wait.as_secs()
            );
            1
        }
    }
}
