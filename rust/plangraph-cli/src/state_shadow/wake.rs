//! The digest wake of one role: wake at every interval tick to read the latest digest, and at
//! once only when the role's event file gained an urgent row (the collector's urgent class:
//! a BLOCKED or FAIL message, red main, a GO or grant, a lease margin, a failing source). A
//! non-urgent row waits for the next tick.
use super::Event;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

const STATE_FILE: &str = "wake.json";
/// The event file reads at most this many new bytes per call; the rest waits for the next.
const READ_CAP: u64 = 4 << 20;

/// Where the wake stands: the event bytes already judged and the last timer wake.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub(super) struct WakeState {
    pub offset: u64,
    pub last_tick: Option<i64>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Wake {
    /// The interval elapsed since the last timer wake (or there was none).
    Tick,
    /// New urgent rows, each named by its source, kind and byte offset in the event file.
    Urgent(Vec<String>),
}

/// Decide one wake from the urgent rows found since the last call. An urgent wake does not
/// move the timer; the next tick still comes one interval after the previous one.
pub(super) fn decide(
    state: &mut WakeState,
    now: i64,
    interval: i64,
    urgent: Vec<String>,
) -> Option<Wake> {
    if !urgent.is_empty() {
        return Some(Wake::Urgent(urgent));
    }
    let due = state
        .last_tick
        .is_none_or(|last| now < last || now.saturating_sub(last) >= interval);
    due.then(|| {
        state.last_tick = Some(now);
        Wake::Tick
    })
}

/// Read the complete rows appended to `events.jsonl` after `offset`; returns the urgent ones
/// and the offset after the last complete row.
fn urgent_rows(directory: &Path, offset: u64) -> io::Result<(Vec<String>, u64)> {
    let mut file = match File::open(directory.join("events.jsonl")) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok((Vec::new(), offset)),
        Err(error) => return Err(error),
    };
    let size = file.metadata()?.len();
    if size < offset {
        return Err(io::Error::other(
            "event file is shorter than the wake offset",
        ));
    }
    file.seek(SeekFrom::Start(offset))?;
    let mut bytes = Vec::new();
    file.take(READ_CAP).read_to_end(&mut bytes)?;
    let complete = bytes
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |end| end + 1);
    let mut urgent = Vec::new();
    let mut at = offset;
    for line in bytes[..complete].split_inclusive(|byte| *byte == b'\n') {
        let event: Event = serde_json::from_slice(line)
            .map_err(|error| io::Error::other(format!("event row at byte {at}: {error}")))?;
        if event.urgent {
            urgent.push(format!("{} {} at byte {at}", event.source, event.kind));
        }
        at += line.len() as u64;
    }
    Ok((urgent, offset + complete as u64))
}

/// One wake check of the role directory at `now`: judge the new rows, persist the state and
/// return the wake to deliver, if any.
pub(super) fn check(directory: &Path, now: i64, interval: i64) -> io::Result<Option<Wake>> {
    let path = directory.join(STATE_FILE);
    let _lock = crate::atomic::lock(&path)?;
    let mut state: WakeState = match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(io::Error::other)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => WakeState::default(),
        Err(error) => return Err(error),
    };
    let (urgent, offset) = urgent_rows(directory, state.offset)?;
    state.offset = offset;
    let wake = decide(&mut state, now, interval, urgent);
    crate::atomic::write(&path, &serde_json::to_vec(&state)?)?;
    Ok(wake)
}

/// The line a wake prints; `QUIET` when there is none.
pub(super) fn line(wake: Option<&Wake>) -> String {
    match wake {
        None => "QUIET".into(),
        Some(Wake::Tick) => "WAKE tick".into(),
        Some(Wake::Urgent(rows)) => format!("WAKE urgent {}", rows.join("; ")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn append(directory: &Path, source: &str, kind: &str, urgent: bool) {
        let mut event = Event::new(source, kind, serde_json::json!({"note": "data"}));
        event.urgent = urgent;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(directory.join("events.jsonl"))
            .unwrap();
        writeln!(file, "{}", serde_json::to_string(&event).unwrap()).unwrap();
    }

    #[test]
    fn a_non_urgent_row_does_not_wake_before_the_tick_and_an_urgent_row_does() {
        let dir = tempfile::tempdir().unwrap();
        let t0 = 1_800_000_000;
        assert_eq!(check(dir.path(), t0, 600).unwrap(), Some(Wake::Tick));
        append(dir.path(), "items", "held", false);
        assert_eq!(check(dir.path(), t0 + 60, 600).unwrap(), None);
        append(dir.path(), "messages", "message", true);
        assert_eq!(
            check(dir.path(), t0 + 120, 600).unwrap(),
            Some(Wake::Urgent(vec!["messages message at byte 89".into()]))
        );
        // The urgent row woke once; the timer kept its schedule.
        assert_eq!(check(dir.path(), t0 + 180, 600).unwrap(), None);
        append(dir.path(), "items", "held", false);
        assert_eq!(check(dir.path(), t0 + 599, 600).unwrap(), None);
        assert_eq!(check(dir.path(), t0 + 600, 600).unwrap(), Some(Wake::Tick));
        assert_eq!(check(dir.path(), t0 + 601, 600).unwrap(), None);
    }

    #[test]
    fn the_interval_is_a_setting_and_a_torn_row_waits_for_its_end() {
        let dir = tempfile::tempdir().unwrap();
        let t0 = 1_800_000_000;
        assert_eq!(check(dir.path(), t0, 300).unwrap(), Some(Wake::Tick));
        assert_eq!(check(dir.path(), t0 + 300, 300).unwrap(), Some(Wake::Tick));
        let mut file = std::fs::File::create(dir.path().join("events.jsonl")).unwrap();
        write!(
            file,
            "{{\"source\":\"main\",\"kind\":\"red\",\"urgent\":true"
        )
        .unwrap();
        assert_eq!(check(dir.path(), t0 + 310, 300).unwrap(), None);
        writeln!(file, ",\"untrusted\":false,\"data\":null}}").unwrap();
        assert_eq!(
            check(dir.path(), t0 + 320, 300).unwrap(),
            Some(Wake::Urgent(vec!["main red at byte 0".into()]))
        );
        assert_eq!(line(None), "QUIET");
        assert_eq!(line(Some(&Wake::Tick)), "WAKE tick");
    }

    #[test]
    fn a_clock_step_back_wakes_and_a_shrunk_event_file_is_an_error() {
        let mut state = WakeState {
            offset: 0,
            last_tick: Some(1_000),
        };
        assert_eq!(decide(&mut state, 900, 600, Vec::new()), Some(Wake::Tick));
        assert_eq!(state.last_tick, Some(900));
        let dir = tempfile::tempdir().unwrap();
        append(dir.path(), "items", "held", false);
        check(dir.path(), 1, 600).unwrap();
        std::fs::write(dir.path().join("events.jsonl"), b"").unwrap();
        assert!(check(dir.path(), 2, 600).is_err());
    }
}
