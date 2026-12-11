//! Read shared records; refresh native overflow through its Python owner.
//! Python watchdog/bad-records.json diagnostics remain unported; malformed rows are skipped.
use crate::errors::ToolError;
use pg_worker_core::run::record::{run_dir, valid_run_id};
use serde_json::{json, Value};
use std::path::Path;

pub(crate) fn valid_item(value: &str) -> bool {
    pg_spawnd::lane_guard::valid_key(value)
}

/// Reject the whole list if any key is invalid so a malformed card cannot name a partial batch.
fn batch_members(card: &Value) -> Option<Vec<Value>> {
    let keys = card["item_keys"].as_array()?;
    if keys.is_empty()
        || keys.len() > pg_spawnd::lane_guard::MAX_KEYS
        || !keys.iter().all(|key| key.as_str().is_some_and(valid_item))
    {
        return None;
    }
    let mut members = Vec::new();
    for key in keys {
        if !members.contains(key) {
            members.push(key.clone());
        }
    }
    Some(members)
}

pub(crate) fn annotate_item(base: &mut Value, card: &Value, events: &mut Vec<Value>) {
    let item = [&card["item_key"], &card["item"]]
        .into_iter()
        .find(|v| !v.is_null() && v.as_str() != Some(""))
        .cloned()
        .or_else(|| {
            std::env::var("PLANGRAPH_SPAWN_ITEM")
                .ok()
                .filter(|s| !s.is_empty())
                .map(Value::String)
        });
    base["item_key"] = match item {
        Some(Value::String(s)) if valid_item(&s) => json!(s),
        Some(_) => {
            if base.get("warnings").is_none() {
                base["warnings"] = json!([]);
            }
            base["warnings"]
                .as_array_mut()
                .unwrap()
                .push(json!("invalid item_key; stored as null"));
            Value::Null
        }
        None => Value::Null,
    };
    // Every role keeps the batch roster: lane_guard::record_keys reads it for writers too.
    if let Some(members) = batch_members(card) {
        base["item_keys"] = Value::Array(members);
    }
    let missing = json!({"event":"seat_item_missing","level":"warning"});
    if base["item_key"].is_null()
        && matches!(base["role"].as_str(), Some("review" | "judge"))
        && !events.contains(&missing)
    {
        events.push(missing);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn mcp_status_list_stays_within_receipt_line_limit() {
        let job_ids: Vec<_> = (0..24).map(|index| format!("job-{index}")).collect();
        let jobs: Vec<_> = job_ids
            .iter()
            .map(|id| json!({"job_id": id, "status": "running", "stdout": "fixture output"}))
            .collect();
        let state = Path::new("fixture-state");
        let record = json!({"jobs": jobs});

        let compact = mcp_run_text(record.clone(), state, false);
        let verbose = mcp_run_text(record.clone(), state, true);
        assert!(compact.lines().count() <= 40);
        assert!(verbose.lines().count() > 40);
        assert_eq!(serde_json::from_str::<Value>(&verbose).unwrap(), record);
        let compact: Value = serde_json::from_str(&compact).unwrap();
        let expected: Vec<_> = job_ids
            .iter()
            .map(|id| json!({"job_id": id, "status": "running"}))
            .collect();
        assert_eq!(compact["jobs"], json!(expected));
    }

    #[test]
    fn batch_item_members_are_ordered_deduplicated_and_all_valid() {
        for (keys, expected) in [
            (
                json!(["demo:B", "demo:A", "demo:B"]),
                json!(["demo:B", "demo:A"]),
            ),
            (json!(["demo:A", "invalid"]), Value::Null),
            (json!(["demo:A", 7]), Value::Null),
            (json!("demo:A"), Value::Null),
            (json!(vec!["demo:A"; 51]), Value::Null),
        ] {
            for role in ["review", "implement"] {
                let card = json!({"item_key": "demo:A", "item_keys": keys});
                let mut record = json!({"role": role});
                annotate_item(&mut record, &card, &mut vec![]);
                assert_eq!(record["item_key"], "demo:A");
                assert_eq!(record["item_keys"], expected, "{role} {keys}");
            }
        }
    }

    #[test]
    fn record_item_key_shape() {
        for key in [
            "plangraph:D-5047".to_owned(),
            "plan.graph-1_test:D-5047.part_2:review".to_owned(),
            format!("p:{}", "x".repeat(180)),
            format!("{}:{}", "p".repeat(19), "x".repeat(180)),
        ] {
            assert!(valid_item(&key), "{key}");
        }
        for key in [
            "garbage".to_owned(),
            ":x".to_owned(),
            "plangraph:".to_owned(),
            "".to_owned(),
            "bad/item".to_owned(),
            "plangraph:D-5047\n".to_owned(),
            "plangraph:D 5047".to_owned(),
            "plängraph:D-5047".to_owned(),
            "plangraph:D-５０４７".to_owned(),
            format!("p:{}", "x".repeat(181)),
            format!("{}:{}", "p".repeat(20), "x".repeat(180)),
        ] {
            assert!(!valid_item(&key), "{key}");
        }
    }

    #[test]
    fn guarded_open_rejects_fifo_without_blocking() {
        let dir = std::env::temp_dir().join(pg_worker_core::run::record::new_run_id());
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("record.json");
        let name = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let (send, receive) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = send.send(open_record(&path).is_err());
        });
        let result = receive.recv_timeout(std::time::Duration::from_secs(2));
        std::fs::remove_dir_all(dir).unwrap();
        assert!(result.unwrap());
    }

    #[test]
    fn guarded_open_rejects_symlink_and_accepts_regular() {
        let dir = std::env::temp_dir().join(pg_worker_core::run::record::new_run_id());
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("record.json");
        std::fs::write(&path, b"{}").unwrap();
        assert!(open_record(&path).is_ok());
        let link = dir.join("link.json");
        std::os::unix::fs::symlink(path, &link).unwrap();
        let rejected = open_record(&link).is_err();
        std::fs::remove_dir_all(dir).unwrap();
        assert!(rejected);
    }
}

pub(crate) use pg_spawnd::record_file::open_record;

pub(crate) fn read_record_file(path: &Path) -> Result<Value, ToolError> {
    use pg_spawnd::record_file::{read_json, ReadError};
    read_json(path).map_err(|error| match error {
        ReadError::Missing => ToolError::Value("unknown run id".into()),
        ReadError::Invalid => ToolError::Value("invalid run record".into()),
    })
}

pub(crate) fn read_record(state: &Path, run_id: &Value) -> Result<Value, ToolError> {
    let id = run_id
        .as_str()
        .filter(|id| valid_run_id(id))
        .ok_or_else(|| ToolError::Value("unknown run id".into()))?;
    let path = run_dir(state, id).map_err(|_| ToolError::Value("unknown run id".into()))?;
    let record = read_record_file(&path.join("record.json"))?;
    if (record["run_kind"] == "native-codex" || record["placed_checkout"].is_string())
        && record["overflow_remote"] == true
        && (record["status"] == "running" || record["ended"].is_null())
    {
        return crate::placement::owner_control(state, &record, "result");
    }
    Ok(record)
}

/// Render an MCP receipt without including the route plan or model output.
fn mcp_receipt(record: &Value, state: &Path) -> Value {
    let mut receipt = serde_json::Map::new();
    let fields = [
        ("run_id", &record["run_id"]),
        ("job_id", &record["job_id"]),
        ("status", &record["status"]),
        ("host", &record["host"]),
        ("leg", &record["chosen_leg"]["id"]),
        ("head_sha", &record["final_head"]),
        ("reason", &record["reason"]),
        ("fetch_cmd", &record["fetch_cmd"]),
        ("seat_group", &record["seat_group"]),
    ];
    for (key, value) in fields.into_iter().chain([
        ("leg", &record["completion"]["leg"]),
        ("leg", &record["plan"]["first_leg"]["id"]),
        ("head_sha", &record["completion"]["head_sha"]),
        ("head_sha", &record["head_sha"]),
        ("head_sha", &record["run_worktree"]["base_sha"]),
        ("head_sha", &record["base_sha"]),
        ("reason", &record["error"]),
        ("reason", &record["placement"]["reason"]),
    ]) {
        if let Some(value) = value.as_str().filter(|value| !value.is_empty()) {
            receipt
                .entry(key)
                .or_insert_with(|| Value::String(value.chars().take(2048).collect()));
        }
    }
    if let Some(id) = record["run_id"].as_str().filter(|id| valid_run_id(id)) {
        let quote = |s: &str| format!("'{}'", s.replace('\'', "'\\''"));
        receipt.insert(
            "wait_cmd".into(),
            serde_json::json!(format!(
                "plangraph-spawn --state {} wait {id}",
                quote(&state.to_string_lossy())
            )),
        );
        receipt.insert(
            "record_path".into(),
            serde_json::json!(state.join("runs").join(id).join("record.json")),
        );
    }
    if let Some(seats) = record["seats"]
        .as_array()
        .or_else(|| record["writers"].as_array())
    {
        let ids: Vec<_> = seats
            .iter()
            .filter_map(|row| row["run_id"].as_str())
            .collect();
        receipt.insert("run_ids".into(), serde_json::json!(ids));
    }
    if let Some(jobs) = record["jobs"].as_array() {
        receipt.insert(
            "jobs".into(),
            serde_json::json!(jobs
                .iter()
                .map(|row| mcp_receipt(row, state))
                .collect::<Vec<_>>()),
        );
    }
    Value::Object(receipt)
}

/// Encode full records on request, with a 40-line ceiling for compact receipts.
pub(crate) fn mcp_run_text(payload: Value, state: &Path, verbose: bool) -> String {
    let record = if verbose {
        payload
    } else {
        mcp_receipt(&payload, state)
    };
    let pretty = serde_json::to_string_pretty(&record).expect("JSON value");
    if !verbose && pretty.lines().count() > 40 {
        record.to_string()
    } else {
        pretty
    }
}

pub(crate) fn list_runs(state: &Path) -> Vec<Value> {
    let mut paths: Vec<_> = std::fs::read_dir(state.join("runs"))
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with("run-"))
        .map(|e| e.path().join("record.json"))
        .collect();
    paths.sort();
    let mut runs = Vec::new();
    for path in paths {
        let Ok(mut record) = read_record_file(&path) else {
            continue;
        };
        if !record.is_object() || !record["run_id"].is_string() {
            continue;
        }
        for (source, dest) in [("parent_session", "parent_session"), ("item", "item_key")] {
            if (dest == "item_key" && record[dest].is_null())
                || (dest != "item_key" && record.get(dest).is_none())
            {
                if let Some(value) = record["completion"].get(source).cloned() {
                    if dest != "item_key" || value.as_str().is_some_and(valid_item) {
                        record[dest] = value;
                    }
                }
            }
        }
        if path.parent().unwrap().join("parent.delivered").exists() {
            record["_completion_acknowledged"] = true.into();
        }
        runs.push(record);
    }
    runs.sort_by(|a, b| {
        b["started"]
            .as_f64()
            .unwrap_or(0.0)
            .total_cmp(&a["started"].as_f64().unwrap_or(0.0))
    });
    runs
}
