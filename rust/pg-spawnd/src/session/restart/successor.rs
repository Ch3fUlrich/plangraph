//! The successor step of `context_guard.py ready`: the ready marker names a checked
//! handoff and card; this starts the role from them directly, proves the start and
//! alerts once when it cannot. The watchdog stays the safety net behind it.

use super::lifecycle::{
    claim_stamp, is_live, launch_spec, lock_role, read_json, release_stamp, row_role, session_id,
    start_role, started_at, Ctx, Host,
};
use serde_json::Value;
use std::path::{Path, PathBuf};

#[derive(Debug, Eq, PartialEq)]
pub enum Outcome {
    /// The successor was started and proven; the ready session was stopped.
    Started(String),
    /// Nothing was launched, for this reason (not an error: another launcher acted).
    Skipped(String),
    /// A launch was needed and failed; one alert was raised.
    Failed(String),
}

fn resolved(base: &Path, value: &Value) -> Option<PathBuf> {
    let path = Path::new(value.as_str().filter(|s| !s.is_empty())?);
    Some(if path.is_absolute() {
        path.to_owned()
    } else {
        base.join(path)
    })
}

/// The handoff a successor starts from: the marker's verified snapshot, else the handoff.
pub fn marker_handoff(marker: &Value) -> Option<PathBuf> {
    let base = resolved(Path::new("/"), &marker["cwd"]).unwrap_or_else(|| PathBuf::from("/"));
    resolved(&base, &marker["handoff_snapshot"]).or_else(|| resolved(&base, &marker["handoff"]))
}

pub fn run(host: &dyn Host, ctx: &Ctx, marker_path: &Path) -> Outcome {
    let Some(marker) = read_json(marker_path) else {
        return Outcome::Skipped("ready marker unreadable".to_owned());
    };
    let (Some(sid), Some(handoff)) = (marker["session_id"].as_str(), marker_handoff(&marker))
    else {
        return Outcome::Skipped("ready marker names no session or handoff".to_owned());
    };
    let rows = match host.roster() {
        Ok(rows) => rows,
        Err(e) => return fail(host, sid, format!("agents roster unreadable: {e}")),
    };
    let Some(own) = rows.iter().find(|r| session_id(r) == sid) else {
        return Outcome::Skipped(format!("session {sid} is not in the agents roster"));
    };
    let role = row_role(own).to_owned();
    // A newer live session of the role already owns it: never start a second one.
    if let Some(newer) = rows.iter().find(|r| {
        session_id(r) != sid
            && row_role(r) == role
            && is_live(r)
            && started_at(r) >= started_at(own)
    }) {
        return Outcome::Skipped(format!(
            "newer live session {} of {role}",
            session_id(newer)
        ));
    }
    let Some(spec) = launch_spec(&ctx.state, &role) else {
        return fail(
            host,
            &role,
            format!(
                "no launch spec for {role}; relaunch by hand from {}",
                handoff.display()
            ),
        );
    };
    let Some(_lock) = lock_role(&ctx.state, &role) else {
        return Outcome::Skipped("another launcher holds the role lock".to_owned());
    };
    if let Err(reason) = claim_stamp(&ctx.state, &role, &handoff, host.now()) {
        return Outcome::Skipped(reason);
    }
    match start_role(host, ctx, &role, &spec, &handoff) {
        Ok(id) => {
            // The ready session has handed the role over; stopping it is the watchdog's job
            // too, so a failure here is not an error.
            let _ = host.run(&["claude".to_owned(), "stop".to_owned(), sid.to_owned()]);
            Outcome::Started(id)
        }
        Err(reason) => {
            release_stamp(&ctx.state, &role);
            fail(
                host,
                &role,
                format!("successor not started from {}: {reason}", handoff.display()),
            )
        }
    }
}

fn fail(host: &dyn Host, who: &str, reason: String) -> Outcome {
    host.alert(&format!("ready successor {who}: {reason}"));
    Outcome::Failed(reason)
}
