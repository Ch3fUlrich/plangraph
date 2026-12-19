//! Count live review seats and find reservations that have finished.
use super::{
    catalog::Bucket,
    slots::{live_leg, slot_dir},
    LOCK_NAME, RESERVATION_TTL, TOKEN_FIELD,
};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// Seats in a bucket: live review runs, plus reservations no run record names yet. A reservation whose
/// token a run record carries is that seat's: the run counts itself and the reservation is finished.
pub(super) fn occupied(
    state: &Path,
    records: impl IntoIterator<Item = impl std::borrow::Borrow<Value>>,
    bucket: &Bucket,
    now: f64,
) -> (usize, Vec<PathBuf>) {
    let mut count = 0;
    let mut named = std::collections::HashSet::new();
    for record in records {
        let r = record.borrow();
        count += usize::from(live_leg(r).is_some_and(|leg| bucket.contains(leg)));
        if let Some(token) = r[TOKEN_FIELD].as_str() {
            named.insert(token.to_owned());
        }
    }
    let dir = slot_dir(state, &bucket.key);
    let mut finished = Vec::new();
    for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
        let path = entry.path();
        let Some(token) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if token == LOCK_NAME {
            continue;
        }
        let Some(at) = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| t.trim().parse::<f64>().ok())
        else {
            continue;
        };
        if named.contains(token) || now - at >= RESERVATION_TTL {
            finished.push(path);
        } else {
            count += 1;
        }
    }
    (count, finished)
}
