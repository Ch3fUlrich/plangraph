//! Writer-place accounting for readiness, placement and target admission.
use pg_worker_core::host_profile::HostProfile;
use serde_json::{json, Value};
use std::{
    io::{Read, Write},
    path::Path,
};

/// Select the role and liveness of a locally owned native run.
pub(crate) fn live_writer(row: &Value) -> bool {
    row["run_kind"] == "native-codex"
        // Native writer launch required the implement role before records carried it.
        && (row["role"].is_null()
            || matches!(row["role"].as_str(), Some("implement" | "writer" | "fix")))
        && matches!(row["status"].as_str(), Some("running" | "waiting"))
        && row["ended"].is_null()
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

fn occupancy(runs: &Value) -> Value {
    json!(runs
        .as_array()
        .into_iter()
        .flatten()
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

fn limit(profile: &Value, project: Option<&str>, fleet: &Value) -> Value {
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
        "occupancy" => occupancy(request),
        "writer-places" => json!(hardware_writer_places(
            &request["cores"],
            &request["total_mb"]
        )),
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
                "record" => json!({"writer_places":places,"writer_capacity_scope":project}),
                _ => {
                    let rows = request["state"]
                        .as_str()
                        .map(|state| occupancy(&json!(crate::records::list_runs(Path::new(state)))))
                        .or_else(|| request.get("runs").map(occupancy));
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
            {"role":"review","run_kind":"native-codex","status":"running","repo":"/fixture/ordinary"},
            {"role":"research","run_kind":"native-codex","status":"running","repo":"/fixture/ordinary"},
            {"role":"implement","run_kind":"native-codex","status":"running","overflow_remote":true},
        ]);
        let seen = occupancy(&rows);
        for (repo, expectation) in [("ordinary", json!([1, 1])), ("standalone", json!([1, 10]))] {
            for (key, values) in [("occupancy", &seen), ("runs", &rows)] {
                let mut request =
                    json!({"profile":policy,"card":{"repo":format!("/fixture/{repo}")},"places":1});
                request[key] = values.clone();
                assert_eq!(decision(&request, "capacity").unwrap(), expectation);
            }
        }
    }
}
