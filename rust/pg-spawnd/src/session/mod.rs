//! Caller-process launch for the fleet's session command.

mod arguments;
mod cargo_env;
mod external_run;
mod identity;
#[cfg(test)]
mod lane_tests;
mod local;
#[cfg(target_os = "linux")]
mod mcp_config;
mod paths;
mod placement;
mod policy;
mod process;
mod remote;
mod request;
mod restart;
mod resume_contract;
pub use restart::cli as lifecycle_cli;
pub mod round_cli;
#[cfg(test)]
mod round_cli_tests;
#[cfg(test)]
mod round_episode_tests;
mod round_host;
#[cfg(test)]
mod round_host_tests;
pub mod round_native;
#[cfg(test)]
mod round_native_tests;
mod round_open;
pub mod round_reader;
pub mod round_signal;
pub mod round_state;
pub mod round_store;
pub mod round_time;
#[cfg(test)]
mod round_time_tests;
pub mod round_types;
pub mod round_wait;
pub mod round_watch;
#[cfg(test)]
mod round_watch_crash_tests;
#[cfg(test)]
mod round_watch_tests;
mod settings;
mod storage;
#[cfg(test)]
mod tests;
mod watchdog_writer;

pub(crate) use external_run::agent_roster;
use external_run::read_writer_prompt;
use local::local;
use paths::{var, Paths};
use regex::Regex;
use request::Request;
use serde::Serialize;
#[cfg(test)]
use serde_json::json;
use serde_json::Value;
use std::{
    io::{self, BufWriter, IsTerminal, Write},
    path::Path,
    sync::LazyLock,
};

/// Read a watchdog attendance lease at Unix time `now`, deleting future-dated leases.
pub fn is_attended(marker: &Path, window: u64, now: f64) -> bool {
    policy::is_attended(marker, window, now)
}

pub fn is_attended_for_stop(marker: &Path, window: u64, now: f64) -> bool {
    policy::is_attended_for_stop(marker, window, now)
}

/// Select a host with the legacy helper's local fallback and diagnostics.
pub fn legacy_host(policy_path: &Path, explicit: Option<&str>) -> Result<String, String> {
    placement::legacy_host(policy_path, explicit)
}

/// Local kernel hostname used when the spawner host identity is unset.
pub fn local_hostname() -> String {
    placement::fs_hostname()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
struct Caps {
    handoff: u64,
    hard: u64,
}

impl Caps {
    fn new(handoff: u64, hard: u64) -> Option<Self> {
        (handoff > 0 && hard > handoff).then_some(Self { handoff, hard })
    }

    fn from_value(value: &Value) -> Option<Self> {
        Self::new(
            value.get("handoff")?.as_u64()?,
            value.get("hard")?.as_u64()?,
        )
    }
}

fn role_of(name: &str) -> &str {
    static SEQ: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"-\d{4,}$").unwrap());
    SEQ.find(name.strip_suffix('\n').unwrap_or(name))
        .map_or(name, |m| &name[..m.start()])
}

/// Run one session launch with fleet policy and settings from the supplied ops directory.
pub fn run(args: Vec<String>, ops: &Path) -> i32 {
    let stdout = io::stdout().lock();
    // A caller with a pipe observes the same output on interruption as it does
    // with the Python launcher, including when no final started line was sent.
    let mut out: Box<dyn Write> = if stdout.is_terminal() || var("PYTHONUNBUFFERED").is_some() {
        Box::new(stdout)
    } else {
        Box::new(BufWriter::new(stdout))
    };
    let paths = Paths::new(ops);
    let result = if args
        .first()
        .is_some_and(|arg| arg == "watchdog-writer-spec")
    {
        watchdog_writer::run(&args[1..], &paths, &mut out)
    } else if args.as_slice() == [remote::FORWARDED_DRY_RUN] {
        remote::preview(io::stdin().lock(), &mut out)
    } else {
        request::launch(args, &paths, &mut out)
    };
    let flushed = out.flush();
    match result.and_then(|code| flushed.map(|()| code)) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("fleet-launch: {error}");
            1
        }
    }
}

/// Add the Claude role instructions to a rendered batch brief.
fn compose_batch(brief: &str) -> String {
    const SKILL: &str = include_str!("../../../../skills/batch-writer/SKILL.md");
    crate::role_header::compose("claude", brief, Some(SKILL))
}
