//! Daemon stop and boot: the pre-shutdown hook writes a fresh handoff and card for every
//! live required role, and the boot resume starts each role without a live session once
//! per boot from its newest real session's pair. An empty respawn record (a session that
//! never ran a turn) is never the source.

use super::lifecycle::{
    claim_stamp, in_role, launch_spec, lock_role, other_live, read_json, role_stopped, session_id,
    spec_host_is_local, start_role, started_at, write_json, Ctx, Host, LockError,
};
use chrono::DateTime;
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
};

const SECTIONS: [&str; 8] = [
    "Goal",
    "Keeper",
    "Done",
    "In flight",
    "Planned",
    "Open",
    "Traps",
    "Drill-down",
];

fn stamp(now: f64) -> String {
    DateTime::from_timestamp(now as i64, 0)
        .map_or_else(String::new, |t| t.format("%Y-%m-%dT%H:%MZ").to_string())
}

fn pair_record(state: &Path, role: &str) -> PathBuf {
    state.join("boot-resume").join(format!("{role}.pair.json"))
}

/// The card of a fresh pair: the previous card under a new header with the stop noted
/// in Traps; a role with no earlier card gets the empty fixed format.
fn fresh_card(previous: Option<&str>, role: &str, name: &str, when: &str) -> String {
    let header = format!("# {role} card · {name} · {when}");
    let note = format!("- {when} claude daemon stop: pair written by the pre-shutdown hook");
    let Some(previous) = previous else {
        let mut out = vec![header];
        for section in SECTIONS {
            out.push(format!("## {section}"));
            out.push(if section == "Traps" {
                note.clone()
            } else {
                "- none".to_owned()
            });
        }
        return out.join("\n") + "\n";
    };
    let mut out = vec![header];
    let mut in_traps = false;
    for line in previous.lines().skip(1) {
        if in_traps && line.starts_with("## ") {
            out.push(note.clone());
            in_traps = false;
        }
        if in_traps && line.trim() == "- none" {
            continue;
        }
        in_traps |= line.trim() == "## Traps";
        out.push(line.to_owned());
    }
    if in_traps {
        out.push(note);
    }
    out.join("\n") + "\n"
}

/// Writes the pair of one role and records it for the boot resume.
fn write_pair(
    ctx: &Ctx,
    role: &str,
    name: &str,
    spec: Option<&Value>,
    now: f64,
) -> std::io::Result<PathBuf> {
    let earlier = spec.and_then(|s| s["handoff"].as_str()).map(PathBuf::from);
    let dir = earlier
        .as_ref()
        .and_then(|p| p.parent())
        .map_or_else(|| ctx.state.join("shutdown").join(role), Path::to_owned);
    fs::create_dir_all(&dir)?;
    let when = stamp(now);
    let stem = format!("shutdown-{role}-{}", when.replace([':', '-'], ""));
    let (handoff, card) = (
        dir.join(format!("{stem}.md")),
        dir.join(format!("{stem}.card.md")),
    );
    let body = earlier
        .as_ref()
        .and_then(|p| fs::read_to_string(p).ok())
        .unwrap_or_default();
    let from = earlier.as_ref().map_or_else(String::new, |p| {
        format!(" Earlier handoff: {}.", p.display())
    });
    fs::write(
        &handoff,
        format!("# {role} shutdown handoff {when}\n\nWritten by the pre-shutdown hook before the claude daemon stopped.{from}\n\n{body}"),
    )?;
    // The role's own card (the spec names it; else the handoff's sibling), with the handoff
    // paths it declares pointing at the fresh handoff so the restart resolves to it.
    let previous = spec
        .and_then(|s| {
            s["card"]
                .as_str()
                .filter(|c| !c.is_empty())
                .map(PathBuf::from)
        })
        .or_else(|| earlier.as_ref().map(|p| p.with_extension("card.md")))
        .and_then(|p| fs::read_to_string(p).ok())
        .map(|text| match &earlier {
            Some(old) => text.replace(&old.display().to_string(), &handoff.display().to_string()),
            None => text,
        });
    fs::write(&card, fresh_card(previous.as_deref(), role, name, &when))?;
    write_json(
        &pair_record(&ctx.state, role),
        &json!({"handoff": handoff, "card": card, "ts": now}),
    )?;
    Ok(handoff)
}

/// A fresh handoff and card for every required role that has a live session.
pub fn pre_shutdown(
    host: &dyn Host,
    ctx: &Ctx,
    roles: &[String],
) -> Vec<(String, Result<PathBuf, String>)> {
    let rows = host.roster().unwrap_or_default();
    let mut out = Vec::new();
    for role in roles {
        let record =
            launch_spec(&ctx.state, role).and_then(|s| s["session_id"].as_str().map(str::to_owned));
        let Some(row) = rows
            .iter()
            .find(|r| in_role(r, role, record.as_deref()) && host.live(r))
        else {
            continue;
        };
        let name = row["name"].as_str().unwrap_or(role);
        let spec = launch_spec(&ctx.state, role);
        let result =
            write_pair(ctx, role, name, spec.as_ref(), host.now()).map_err(|e| e.to_string());
        if let Err(error) = &result {
            host.alert(&format!(
                "pre-shutdown pair for {role} not written: {error}"
            ));
        }
        out.push((role.clone(), result));
    }
    out
}

#[derive(Debug, Eq, PartialEq)]
pub enum Resume {
    Started(String),
    Skipped(String),
    Failed(String),
}

/// Starts `role` from its newest real session once per `boot_id`.
pub fn boot_resume(host: &dyn Host, ctx: &Ctx, role: &str, boot_id: &str) -> Resume {
    let record = ctx.state.join("boot-resume").join(format!("{role}.json"));
    if read_json(&record).is_some_and(|r| r["boot_id"] == boot_id) {
        return Resume::Skipped("already resumed once this boot".to_owned());
    }
    if role_stopped(&ctx.state, role) {
        return Resume::Skipped("role deliberately stopped".to_owned());
    }
    if launch_spec(&ctx.state, role).is_some_and(|spec| !spec_host_is_local(&spec, &ctx.host)) {
        return Resume::Skipped("role is placed on another host".to_owned());
    }
    let rows = match host.roster() {
        Ok(rows) => rows,
        // The roster is unknown, so nothing is recorded: the next boot step retries.
        Err(e) => {
            return Resume::Failed(alert(host, role, format!("agents roster unreadable: {e}")))
        }
    };
    if other_live(host, &rows, &ctx.state, role, "").is_some() {
        return Resume::Skipped("a live session of the role exists".to_owned());
    }
    let record_session =
        launch_spec(&ctx.state, role).and_then(|s| s["session_id"].as_str().map(str::to_owned));
    let role_rows: Vec<&Value> = rows
        .iter()
        .filter(|r| in_role(r, role, record_session.as_deref()))
        .collect();
    let Some(spec) = launch_spec(&ctx.state, role) else {
        return Resume::Failed(alert(
            host,
            role,
            format!("no launch spec for {role}; relaunch by hand"),
        ));
    };
    // Newest real session: the newest row with an assistant turn, never an empty record.
    let mut real: Vec<&&Value> = role_rows.iter().collect();
    real.sort_by(|a, b| started_at(b).total_cmp(&started_at(a)));
    let real = real
        .into_iter()
        .find(|r| host.assistant_turn(session_id(r)));
    let Some(real) = real else {
        return Resume::Failed(alert(
            host,
            role,
            format!("no real session of {role} to resume (empty respawn records only)"),
        ));
    };
    // The shutdown pair counts when it was written after the real session started; an older
    // pair belongs to an earlier session and the spec's handoff is the newer truth.
    let handoff = read_json(&pair_record(&ctx.state, role))
        .filter(|p| p["ts"].as_f64().unwrap_or(0.0) * 1000.0 >= started_at(real))
        .and_then(|p| p["handoff"].as_str().map(PathBuf::from))
        .filter(|p| p.is_file())
        .or_else(|| spec["handoff"].as_str().map(PathBuf::from));
    let Some(handoff) = handoff.filter(|p| p.is_file()) else {
        return Resume::Failed(alert(
            host,
            role,
            format!("no readable handoff to resume {role} from"),
        ));
    };
    let _lock = match lock_role(&ctx.state, role) {
        Ok(lock) => lock,
        Err(LockError::Busy) => {
            return Resume::Skipped("another launcher holds the role lock".to_owned())
        }
        Err(LockError::Io(e)) => {
            return Resume::Failed(alert(host, role, format!("role lock unusable: {e}")))
        }
    };
    // Under the lock the boot record and the roster are read again: a launcher that held the
    // lock before may have started the role.
    if read_json(&record).is_some_and(|r| r["boot_id"] == boot_id) {
        return Resume::Skipped("already resumed once this boot".to_owned());
    }
    match host.roster() {
        Ok(rows) if other_live(host, &rows, &ctx.state, role, "").is_some() => {
            return Resume::Skipped("a live session of the role exists".to_owned());
        }
        Ok(_) => {}
        Err(e) => {
            return Resume::Failed(alert(host, role, format!("agents roster unreadable: {e}")));
        }
    }
    if let Err(reason) = host.handoff_check() {
        return Resume::Failed(alert(host, role, reason));
    }
    if let Err(reason) = claim_stamp(&ctx.state, role, &handoff, host.now()) {
        return Resume::Skipped(reason);
    }
    // Durable before the side effect: a crash after the launch must not launch again at boot.
    let marked = write_json(
        &record,
        &json!({"boot_id": boot_id, "ts": host.now(), "from": session_id(real)}),
    );
    if let Err(e) = marked {
        return Resume::Failed(alert(
            host,
            role,
            format!("boot record unwritable: {e}; no launch"),
        ));
    }
    match start_role(host, ctx, role, &spec, &handoff) {
        Ok(id) => Resume::Started(id),
        Err(reason) => Resume::Failed(alert(
            host,
            role,
            format!("boot resume from {}: {reason}", handoff.display()),
        )),
    }
}

fn alert(host: &dyn Host, role: &str, reason: String) -> String {
    host.alert(&format!("boot resume {role}: {reason}"));
    reason
}
