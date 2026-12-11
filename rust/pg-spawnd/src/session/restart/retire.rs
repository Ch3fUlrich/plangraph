//! Retirement of a predecessor: once the newest live session of a required role has an
//! assistant turn, every older live session of that role is stopped, whoever started the
//! newest one (ready step, watchdog or the launcher by hand).

use super::lifecycle::{
    counter_of, in_role, launch_spec, session_id, started_at, stop_verified, Ctx, Host,
};
use serde_json::Value;

/// The attended window used when a role's launch record names none (seconds).
const DEFAULT_WINDOW_S: u64 = 1800;

/// What retirement did for one role.
#[derive(Debug, Default, Eq, PartialEq)]
pub struct Retirement {
    pub role: String,
    /// Sessions that left the roster after the stop.
    pub retired: Vec<String>,
    /// Sessions that stayed live after the stop (an interactive one, a failed stop).
    pub failed: Vec<String>,
}

fn known_start(row: &Value) -> bool {
    started_at(row) > 0.0
}

/// Stops the older live sessions of each of `roles`. Never stops the newest session with an
/// assistant turn, a role's only live session, a session the owner typed into within its
/// attended window, an interactive session or a role outside `roles`. A role is skipped, with
/// a log line, unless every live row has a known start time that agrees with its name counter.
pub fn retire_older(host: &dyn Host, ctx: &Ctx, roles: &[String]) -> Vec<Retirement> {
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
        if live.len() < 2 {
            continue;
        }
        // Fail closed: a row without a start time, or an order the counters contradict, may
        // be a new or resumed session that would sort as the oldest.
        let order_known = live.iter().all(|r| known_start(r))
            && live.iter().all(|a| {
                live.iter()
                    .all(|b| match (counter_of(a, role), counter_of(b, role)) {
                        (Some(x), Some(y)) => (x < y) == (started_at(a) < started_at(b)) || x == y,
                        _ => false,
                    })
            });
        if !order_known {
            eprintln!("session-lifecycle: retire {role}: start order unknown, skipped");
            continue;
        }
        let Some(newest) = live
            .iter()
            .filter(|r| host.assistant_turn(session_id(r)))
            .max_by(|a, b| started_at(a).total_cmp(&started_at(b)))
        else {
            continue;
        };
        let mut result = Retirement {
            role: role.clone(),
            ..Retirement::default()
        };
        for old in live
            .iter()
            .filter(|r| session_id(r) != session_id(newest) && started_at(r) < started_at(newest))
        {
            let id = session_id(old);
            // `claude stop` ends daemon background jobs only: an interactive one is the owner's.
            if id.is_empty() || old["kind"] == "interactive" || host.attended(id, window) {
                continue;
            }
            if stop_verified(host, id) {
                result.retired.push(id.to_owned());
            } else {
                result.failed.push(id.to_owned());
            }
        }
        if !result.retired.is_empty() || !result.failed.is_empty() {
            done.push(result);
        }
    }
    done
}
