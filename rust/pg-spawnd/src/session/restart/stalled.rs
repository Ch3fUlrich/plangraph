//! Detect required sessions that are alive and waiting for a tool result.

use super::lifecycle::{
    launch_spec, read_json, role_stopped, spec_host_is_local, write_json, Ctx, Host,
};
use crate::session::{
    paths::basename,
    request::valid_id,
    round_cli::transcript_path_at,
    round_reader::{Prev, Reader},
    storage,
};
use serde_json::{json, Value};
use std::{fs, io, path::Path};

const STALL_MS: i64 = 30 * 60 * 1000;

/// A pending tool is evidence that an active turn is owed a result.
fn stalled_tool(reader: &Reader, now_ms: i64) -> Option<(i64, &str)> {
    let last = reader.last_record_ms?;
    if now_ms.saturating_sub(last) < STALL_MS
        || matches!(reader.prev, Some(Prev::Assistant { end_turn: true }))
    {
        return None;
    }
    let tool = reader
        .open
        .values()
        .max_by(|a, b| (a.started_ms, a.name.as_str()).cmp(&(b.started_ms, b.name.as_str())))?;
    let name = if !tool.name.is_empty()
        && tool.name.len() <= 128
        && tool
            .name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
    {
        &tool.name
    } else {
        "unknown"
    };
    Some((last, name))
}

/// Alert once per quiet transcript position of a required session on this host.
pub(super) fn check(
    host: &dyn Host,
    ctx: &Ctx,
    config: &Path,
    roles: &[String],
    has_live_process: impl Fn(&Value) -> bool,
) -> io::Result<()> {
    let rows = host.roster()?;
    let now = (host.now() * 1000.0) as i64;
    for role in roles.iter().filter(|role| {
        basename(role)
            && role
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    }) {
        let Some(spec) = launch_spec(&ctx.state, role) else {
            continue;
        };
        if role_stopped(&ctx.state, role) || !spec_host_is_local(&spec, &ctx.host) {
            continue;
        }
        let Some(id) = spec["session_id"].as_str().filter(|id| valid_id(id)) else {
            continue;
        };
        let Some(cwd) = spec["cwd"].as_str().filter(|cwd| !cwd.is_empty()) else {
            continue;
        };
        if !rows
            .iter()
            .any(|row| row["sessionId"] == id && host.live(row) && has_live_process(row))
        {
            continue;
        }
        let text = match fs::read_to_string(transcript_path_at(config, cwd, id)) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        let reader = Reader::read(id, &text);
        let Some((last, tool)) = stalled_tool(&reader, now) else {
            continue;
        };
        let Ok(_lock) = storage::role_lock(&ctx.state, role) else {
            continue;
        };
        if launch_spec(&ctx.state, role).is_none_or(|current| current["session_id"] != id) {
            continue;
        }
        let receipt = ctx
            .state
            .join("stalled-sessions")
            .join(format!("{role}.json"));
        let current = json!({"session_id": id, "last_record_ms": last});
        if read_json(&receipt).as_ref() == Some(&current) {
            continue;
        }
        host.alert(&format!("STALLED {role} session={id} pending_tool={tool}"));
        write_json(&receipt, &current)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::stalled_tool;
    use crate::session::round_reader::Reader;

    #[test]
    fn transcript_stalls_at_thirty_minutes_and_names_pending_tool() {
        let transcript = r#"{"type":"assistant","timestamp":"2026-01-01T00:00:00Z","message":{"content":[{"type":"tool_use","id":"one","name":"Read","input":{}}]}}"#;
        let reader = Reader::read("fixture", transcript);
        let last = reader.last_record_ms.unwrap();
        assert_eq!(stalled_tool(&reader, last + 29 * 60_000), None);
        assert_eq!(
            stalled_tool(&reader, last + 31 * 60_000),
            Some((last, "Read"))
        );
        let closed = format!(
            "{transcript}\n{}",
            r#"{"type":"user","timestamp":"2026-01-01T00:01:00Z","message":{"content":[{"type":"tool_result","tool_use_id":"one"}]}}"#
        );
        assert_eq!(
            stalled_tool(&Reader::read("fixture", &closed), last + 61 * 60_000),
            None
        );
    }
}
