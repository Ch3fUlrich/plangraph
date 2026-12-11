//! Retirement of a predecessor: once the newest live session of a required role has an
//! assistant turn, every older live session of that role is stopped, whoever started the
//! newest one (ready step, watchdog or the launcher by hand).

use super::lifecycle::{in_role, launch_spec, session_id, started_at, stop, Ctx, Host};
use serde_json::Value;

/// The attended window used when a role's launch record names none (seconds).
const DEFAULT_WINDOW_S: u64 = 1800;

/// Stops the older live sessions of each of `roles`; returns the role and the ids stopped.
/// Never stops the newest session with an assistant turn, a role's only live session, a
/// session the owner typed into within its attended window or a role outside `roles`.
pub fn retire_older(host: &dyn Host, ctx: &Ctx, roles: &[String]) -> Vec<(String, Vec<String>)> {
    let Ok(rows) = host.roster() else {
        return Vec::new();
    };
    let mut done = Vec::new();
    for role in roles {
        let spec = launch_spec(&ctx.state, role);
        let record = spec
            .as_ref()
            .and_then(|s| s["session_id"].as_str().map(str::to_owned));
        let window = spec
            .as_ref()
            .and_then(|s| s["attended_window_s"].as_u64())
            .unwrap_or(DEFAULT_WINDOW_S);
        let live: Vec<&Value> = rows
            .iter()
            .filter(|r| in_role(r, role, record.as_deref()) && host.live(r))
            .collect();
        let Some(newest) = live
            .iter()
            .filter(|r| host.assistant_turn(session_id(r)))
            .max_by(|a, b| started_at(a).total_cmp(&started_at(b)))
        else {
            continue;
        };
        let mut stopped = Vec::new();
        for old in live
            .iter()
            .filter(|r| session_id(r) != session_id(newest) && started_at(r) < started_at(newest))
        {
            let id = session_id(old);
            if id.is_empty() || host.attended(id, window) {
                continue;
            }
            stop(host, id);
            stopped.push(id.to_owned());
        }
        if !stopped.is_empty() {
            done.push((role.clone(), stopped));
        }
    }
    done
}
