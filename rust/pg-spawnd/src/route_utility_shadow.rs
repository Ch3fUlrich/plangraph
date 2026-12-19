//! Shadow ranking: each route appends the live leg order beside the order its utility
//! (`u_core`) would give. The shadow log keeps the current and one rotated generation.
use serde_json::{json, Value};
use std::{
    fs,
    io::Write,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

pub(crate) const LOG: &str = "route-utility-shadow.jsonl";
/// The log rotates to `<LOG>.1` once it reaches this size.
const ROTATE_BYTES: u64 = 32 * 1024 * 1024;

/// The shadow line of one route plan: the routed legs in live order, the same legs by
/// descending `u_core` (unmeasured legs last, ties in live order), and whether both pick
/// the same first leg.
pub(crate) fn line(role: &str, plan: &Value, ts: f64) -> Value {
    let live: Vec<&str> = plan["legs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|leg| leg["id"].as_str())
        .collect();
    let scores: serde_json::Map<String, Value> = plan["candidates"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| Some((row["leg"].as_str()?, row)))
        .filter(|(leg, _)| live.contains(leg))
        .map(|(leg, row)| (leg.to_owned(), row["u_core"].clone()))
        .collect();
    let score = |leg: &str| scores.get(leg).and_then(Value::as_f64);
    let mut utility = live.clone();
    utility.sort_by(|a, b| match (score(a), score(b)) {
        (Some(a), Some(b)) => b.total_cmp(&a),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    });
    let unmeasured: Vec<&str> = live
        .iter()
        .copied()
        .filter(|leg| score(leg).is_none())
        .collect();
    json!({
        "ts": ts,
        "role": role,
        "live": live,
        "utility": utility,
        "u_core": live.iter().map(|leg| (leg.to_string(), json!(score(leg)))).collect::<serde_json::Map<_, _>>(),
        "unmeasured": unmeasured,
        "top_agrees": live.first().map(|first| utility.first() == Some(first)),
    })
}

/// Append the shadow line of `text` (a route plan) to the state's log. A plan that is not
/// JSON or a write failure is skipped: the shadow never fails a route.
pub(crate) fn record(state: &Path, role: &str, text: &str) {
    let Ok(plan) = serde_json::from_str::<Value>(text) else {
        return;
    };
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64());
    let mut bytes = line(role, &plan, ts).to_string().into_bytes();
    bytes.push(b'\n');
    let path = state.join(LOG);
    if fs::metadata(&path).is_ok_and(|meta| meta.len() >= ROTATE_BYTES) {
        let _ = fs::rename(&path, state.join(format!("{LOG}.1")));
    }
    let mut options = fs::OpenOptions::new();
    options.append(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    if let Ok(mut file) = options.open(&path) {
        let _ = file.write_all(&bytes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan() -> Value {
        json!({
            "legs": [{"id": "static-first"}, {"id": "best"}, {"id": "unmeasured"}, {"id": "mid"}],
            "candidates": [
                {"leg": "static-first", "u_core": 1.5},
                {"leg": "best", "u_core": 9.0},
                {"leg": "unmeasured", "u_core": null},
                {"leg": "mid", "u_core": 4.0},
                {"leg": "skipped", "u_core": 99.0, "reason": "down"}
            ]
        })
    }

    #[test]
    fn utility_order_ranks_routed_legs_by_u_core_with_unmeasured_last() {
        let line = line("research", &plan(), 7.0);
        assert_eq!(
            line["live"],
            json!(["static-first", "best", "unmeasured", "mid"])
        );
        assert_eq!(
            line["utility"],
            json!(["best", "mid", "static-first", "unmeasured"])
        );
        assert_eq!(line["unmeasured"], json!(["unmeasured"]));
        assert_eq!(line["top_agrees"], false);
        assert_eq!(line["u_core"]["best"], 9.0);
        assert!(line["u_core"].get("skipped").is_none());
        assert_eq!(line["role"], "research");
    }

    #[test]
    fn an_empty_route_has_no_top_comparison() {
        let line = line("review", &json!({"legs": [], "candidates": []}), 1.0);
        assert_eq!(line["top_agrees"], Value::Null);
        assert_eq!(line["utility"], json!([]));
    }

    #[test]
    fn record_appends_one_line_per_route_and_skips_non_json() {
        let dir = tempfile::tempdir().unwrap();
        record(dir.path(), "implement", &plan().to_string());
        record(dir.path(), "implement", "not json");
        record(dir.path(), "review", &plan().to_string());
        let text = fs::read_to_string(dir.path().join(LOG)).unwrap();
        let roles: Vec<String> = text
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap()["role"].to_string())
            .collect();
        assert_eq!(roles, ["\"implement\"", "\"review\""]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(dir.path().join(LOG))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }
}
