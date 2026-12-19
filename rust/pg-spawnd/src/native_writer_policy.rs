//! Writer-place accounting for readiness, placement and target admission.
use pg_worker_core::host_profile::HostProfile;
use serde_json::{json, Value};
use std::{
    io::{Read, Write},
    path::Path,
};

/// Select locally owned native runs that currently occupy a writer place.
pub(crate) fn live_writer(row: &Value) -> bool {
    row["run_kind"] == "native-codex"
        // Native writer launch required the implement role before records carried it.
        && (row["role"].is_null()
            || matches!(row["role"].as_str(), Some("implement" | "writer" | "fix")))
        && matches!(row["status"].as_str(), Some("running" | "waiting"))
        && row["ended"].is_null()
        && row["writer_place_released"] != true
        && row["origin_receipt"] != true
        && row["overflow_remote"] != true
}

fn project_keys(row: &Value) -> Value {
    let card = &row["card"];
    let repo = card["repo"].as_str().or_else(|| row["repo"].as_str());
    let item = card["item_key"]
        .as_str()
        .or_else(|| card["item"].as_str())
        .or_else(|| row["item_key"].as_str())
        .or_else(|| row["item_keys"][0].as_str());
    json!({
        "repo": repo.map(|path| path.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().unwrap_or_default()),
        "project": item.and_then(|key| key.split_once(':').map(|(project, _)| project)),
    })
}

/// Project occupied native writer places into the readiness protocol.
fn occupancy<'a>(runs: impl IntoIterator<Item = &'a Value>) -> Value {
    json!(runs
        .into_iter()
        .filter(|row| live_writer(row))
        .map(project_keys)
        .collect::<Vec<_>>())
}

fn scope<'a>(profile: &'a Value, keys: &Value) -> Option<&'a str> {
    let limits = profile["project_writer_places"].as_object()?;
    [keys["repo"].as_str(), keys["project"].as_str()]
        .into_iter()
        .flatten()
        .find_map(|key| limits.get_key_value(key).map(|(id, _)| id.as_str()))
}

/// Controllers need an explicit host-wide limit before native writers can use their places.
fn limit(profile: &Value, project: Option<&str>, fleet: &Value) -> Value {
    let controller_without_places = profile["orchestration_only"] == true
        && profile["writer_places"].as_u64().unwrap_or_default() == 0;
    if controller_without_places
        || profile["roles"]
            .as_array()
            .is_some_and(|roles| !roles.iter().any(|role| role == "implement"))
    {
        return json!(0);
    }
    project.map_or_else(
        || fleet.clone(),
        |name| profile["project_writer_places"][name].clone(),
    )
}

/// Derive the default native writer limit from effective CPU and total RAM in MiB.
fn hardware_writer_places(cores: &Value, total_mb: &Value) -> Option<u64> {
    Some((cores.as_i64()?.max(0) as u64 / 4).min(total_mb.as_i64()?.max(0) as u64 / (6 * 1024)))
}

/// Evaluate one request against compact readiness evidence or current target records.
fn decision(request: &Value, action: &str) -> Result<Value, String> {
    Ok(match action {
        "occupancy" => occupancy(request.as_array().into_iter().flatten()),
        "writer-places" => json!(hardware_writer_places(
            &request["cores"],
            &request["total_mb"]
        )),
        "duplicate-batch" => {
            let state = crate::state::resolve_state(None, |key| std::env::var_os(key))?;
            match check_card(&state, request) {
                Ok(()) => json!({"admitted":true}),
                Err(error) => json!({"admitted":false,"error":error}),
            }
        }
        "profile" => {
            if !request["profile"].is_object() {
                return Err("native writer registry entry must be an object".into());
            }
            let mut merged = request["profile"].clone();
            let path = Path::new(
                request["path"]
                    .as_str()
                    .ok_or("writer profile path missing")?,
            );
            match std::fs::read_to_string(path) {
                Ok(data) => match HostProfile::parse(&data) {
                    Ok(profile) => {
                        if let Some(limit) = profile.writer_limit() {
                            merged["writer_places"] = json!(limit);
                        }
                        merged["project_writer_places"] = json!(profile.project_writer_places);
                    }
                    Err(_) => {
                        merged["writer_places"] = json!(0);
                        merged["project_writer_places"] = json!({});
                    }
                },
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => {
                    merged["writer_places"] = json!(0);
                    merged["project_writer_places"] = json!({});
                }
            }
            merged
        }
        "limit" | "capacity" | "record" => {
            let profile = &request["profile"];
            let project = scope(profile, &project_keys(&request["card"]));
            let places = limit(profile, project, &request["places"]);
            match action {
                "limit" => places,
                "record" => registration(request, places, project),
                _ => {
                    let rows = if let Some(state) = request["state"].as_str() {
                        let state = Path::new(state);
                        if request["card"]["lane_admitted"] == true {
                            check_card(state, request)?;
                        }
                        Some(occupancy(&crate::records::local_writer_records(state)))
                    } else {
                        request
                            .get("runs")
                            .map(|runs| occupancy(runs.as_array().into_iter().flatten()))
                    };
                    let observed = rows.as_ref().unwrap_or(&request["occupancy"]);
                    let count = observed
                        .as_array()
                        .map(|rows| {
                            rows.iter()
                                .filter(|keys| scope(profile, keys) == project)
                                .count() as u64
                        })
                        .or_else(|| project.is_none().then(|| observed.as_u64()).flatten());
                    json!([count, places])
                }
            }
        }
        _ => return Err("unknown native writer policy action".into()),
    })
}

/// Keep the batch destination and the bootstrap identity on the first durable record.
fn registration(request: &Value, places: Value, project: Option<&str>) -> Value {
    let record = json!({"writer_places":places,"writer_capacity_scope":project,
        "push_ref":request["card"]["push_ref"]});
    #[cfg(target_os = "linux")]
    if let Some((pid, started)) = crate::writer_control::bootstrap_identity() {
        let mut record = record;
        record["pid"] = json!(pid);
        record["pid_start"] = json!(started);
        return record;
    }
    record
}

/// Preserve the refusal reason for placement and target callers.
fn check_card(state: &Path, request: &Value) -> Result<(), String> {
    crate::native_batch_admission::check_card(state, &request["card"])
        .map_err(|error| error.into_error_data().message.into_owned())
}

/// JSON bridge for the Python dispatch boundary.
pub(crate) fn execute(
    action: &[String],
    input: impl Read,
    out: &mut dyn Write,
) -> Result<(), String> {
    let [action] = action else {
        return Err("native-writer-policy requires an action".into());
    };
    let mut bytes = Vec::new();
    input
        .take(64 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > 64 * 1024 * 1024 {
        return Err("native writer policy input is too large".into());
    }
    let request: Value =
        serde_json::from_slice(&bytes).map_err(|_| "invalid native writer policy JSON")?;
    writeln!(out, "{}", decision(&request, action)?).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Local admission frees proven dead writer places while retaining live and unknown owners.
    #[cfg(target_os = "linux")]
    #[test]
    fn placement_counts_only_live_or_unverified_local_writer_owners() {
        use pg_worker_core::run::{group_unix::proc_start_time, record::run_dir};

        let state = tempfile::tempdir().unwrap();
        let pid = std::process::id();
        let ticks = proc_start_time(Path::new("/proc"), pid).unwrap();
        for (name, start) in [
            ("run-live", json!(ticks)),
            ("run-reused", json!(ticks + 1)),
            ("run-unknown", Value::Null),
        ] {
            let dir = run_dir(state.path(), name).unwrap();
            std::fs::create_dir_all(&dir).unwrap();
            let row = json!({"run_id":name,"run_kind":"native-codex","status":"running",
                "pid":pid,"pid_start":start});
            std::fs::write(dir.join("record.json"), row.to_string()).unwrap();
        }
        let request = json!({"state":state.path(),"places":3});
        assert_eq!(decision(&request, "capacity").unwrap(), json!([2, 3]));
    }

    #[test]
    fn writer_places_support_one_writer_per_four_cores_and_six_gib() {
        for (cores, total_mb, expected) in [(31, 36 * 1024 - 1, 5), (32, 96 * 1024, 8), (0, 0, 0)] {
            let request = json!({"cores": cores, "total_mb": total_mb});
            assert_eq!(decision(&request, "writer-places").unwrap(), expected);
        }
        assert_eq!(
            decision(&json!({"profile":{}}), "writer-places").unwrap(),
            Value::Null
        );
    }

    #[test]
    fn fleet_excludes_project_writers_and_non_writer_roles() {
        let policy = json!({"project_writer_places":{"standalone":10}});
        let rows = json!([
            {"role":"implement","run_kind":"native-codex","status":"waiting","item_key":"standalone:T"},
            {"role":"implement","run_kind":"native-codex","status":"running","repo":"/fixture/ordinary"},
            {"role":"implement","run_kind":"native-codex","status":"running","repo":"/fixture/ordinary",
             "writer_place_released":true,"capacity_wait":{"phase":"fast-checks","reason":"fast_checks_busy"}},
            {"role":"review","run_kind":"native-codex","status":"running","repo":"/fixture/ordinary"},
            {"role":"research","run_kind":"native-codex","status":"running","repo":"/fixture/ordinary"},
            {"role":"implement","run_kind":"native-codex","status":"running","overflow_remote":true},
        ]);
        let seen = occupancy(rows.as_array().unwrap());
        for (repo, expectation) in [("ordinary", json!([1, 1])), ("standalone", json!([1, 10]))] {
            for (key, values) in [("occupancy", &seen), ("runs", &rows)] {
                let mut request =
                    json!({"profile":policy,"card":{"repo":format!("/fixture/{repo}")},"places":1});
                request[key] = values.clone();
                assert_eq!(decision(&request, "capacity").unwrap(), expectation);
            }
        }
    }

    /// A registry role restriction wins over both host-wide and project reservations.
    #[test]
    fn native_writer_capacity_respects_registry_roles() {
        let mut request = json!({
            "profile":{"roles":["orchestrate","review"],
                       "project_writer_places":{"fixture":3}},
            "card":{"item_key":"fixture:WAITING"},
            "places":2,
            "occupancy":[]
        });
        assert_eq!(decision(&request, "limit").unwrap(), 0);
        assert_eq!(decision(&request, "capacity").unwrap(), json!([0, 0]));
        request["profile"]["roles"] = json!(["implement", "review"]);
        assert_eq!(decision(&request, "limit").unwrap(), 3);
    }

    /// A controller's explicit places are used during placement and target admission.
    #[test]
    fn controller_writer_capacity_honors_explicit_places() {
        let mut request = json!({
            "profile":{"orchestration_only":true,"writer_places":2},
            "places":2
        });
        assert_eq!(decision(&request, "limit").unwrap(), 2);
        for occupied in [0, 1, 2] {
            request["occupancy"] = json!(occupied);
            assert_eq!(
                decision(&request, "capacity").unwrap(),
                json!([occupied, 2])
            );
        }
        assert_eq!(decision(&request, "record").unwrap()["writer_places"], 2);

        request["profile"]["writer_places"] = json!(0);
        request["places"] = json!(0);
        assert_eq!(decision(&request, "limit").unwrap(), 0);
        assert_eq!(decision(&request, "capacity").unwrap(), json!([2, 0]));
    }
}

/// A controller without explicit host places cannot use hardware or project capacity.
#[cfg(test)]
#[test]
fn orchestration_only_host_cannot_place_native_writers() {
    let request = json!({
        "profile":{"orchestration_only":true,"project_writer_places":{"demo":4}},
        "card":{"item_keys":["demo:ITEM"]}, "places":8
    });
    assert_eq!(decision(&request, "limit").unwrap(), 0);
    assert_eq!(decision(&request, "capacity").unwrap()[1], 0);
}
