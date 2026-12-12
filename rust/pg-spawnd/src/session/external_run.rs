//! Fleet session registration and roster evidence for lifecycle recovery.

use super::{arguments::Arguments, policy::Admission, process};
use crate::external_run::Registered;
use pg_worker_core::turn_budget::safe_name;
use serde_json::{json, Value};
use std::{
    io,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

const ADMITTED_FIELDS: [&str; 5] = [
    "item_keys",
    "lane_override",
    "admitted_base",
    "brief_path",
    "cwd",
];

/// Read the initial launch input in the target checkout and pin its typed base.
pub(super) fn fresh_prompt(prompt: &Path, cwd: &Path) -> io::Result<(String, Value)> {
    fresh_prompt_with(prompt, cwd, check_writer_lanes)
}

/// Validate typed membership before handing out the writer brief.
pub(super) fn fresh_prompt_with(
    prompt: &Path,
    cwd: &Path,
    check: impl FnOnce(&Path, &[String], Option<&str>) -> io::Result<()>,
) -> io::Result<(String, Value)> {
    let text = super::paths::read_text(prompt)?;
    let cwd = cwd.canonicalize()?;
    let (brief, batch) =
        crate::batch_writer_brief::render_input(&text, &cwd).map_err(io::Error::other)?;
    let Some(batch) = batch else {
        return Ok((text, json!({})));
    };
    let base = pin_base(&cwd, &batch.base)?;
    let keys = crate::lane_guard::canonical_keys(&batch.item_keys);
    check(&cwd, &keys, batch.lane_override.as_deref())?;
    let admitted = json!({
        "item_keys":keys, "lane_override":batch.lane_override, "admitted_base":base,
        "brief_path":prompt.canonicalize()?, "cwd":cwd,
    });
    Ok((super::compose_batch(&brief), admitted))
}

/// Use the same host roster and Keeper checks as the native writer adapter.
fn check_writer_lanes(cwd: &Path, keys: &[String], reason: Option<&str>) -> io::Result<()> {
    let state = spawner_state()?;
    crate::lane_launch::check_writer_lanes(
        &state,
        Some(cwd),
        keys,
        reason,
        crate::lane_keeper::admit,
    )
    .map(|_| ())
    .map_err(|error| io::Error::other(error.message))
}

/// Resolve only commits actually available to git in the launch checkout.
pub(super) fn pin_base(cwd: &Path, base: &str) -> io::Result<String> {
    crate::head_gate::git(
        cwd,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{base}^{{commit}}"),
        ],
    )
    .map_err(|error| io::Error::other(format!("lane_base: {base:?}: {error}")))
}

/// Resolve the host's spawner state independently of its fleet launch directory.
pub(super) fn spawner_state() -> io::Result<PathBuf> {
    crate::state::resolve_state(None, |key| std::env::var_os(key)).map_err(io::Error::other)
}

/// Recover a respawn's gate inputs from the authoritative spawner run record.
pub(super) fn restart_admitted(state: &Path, spec: &Value) -> io::Result<Value> {
    let Some(id) = spec.get("run_id") else {
        if spec["batch_admitted"] == true || spec.get("admitted_base").is_some() {
            return Err(io::Error::other("admitted fleet launch has no run_id"));
        }
        return Ok(json!({}));
    };
    let id = id
        .as_str()
        .filter(|id| pg_worker_core::run::record::valid_run_id(id))
        .ok_or_else(|| io::Error::other("invalid original fleet run_id"))?;
    let original = crate::record_file::read_json(&state.join("runs").join(id).join("record.json"))
        .map_err(|error| io::Error::other(format!("could not read original {id}: {error:?}")))?;
    if original["run_id"] != id || original["run_kind"] != "fleet-session" {
        return Err(io::Error::other(
            "original record does not identify the fleet run",
        ));
    }
    if original.get("admitted_base").is_none() {
        if spec["batch_admitted"] == true {
            return Err(io::Error::other(
                "original fleet run has no batch admission",
            ));
        }
        return Ok(json!({}));
    }
    let mut admitted = serde_json::Map::new();
    for key in ADMITTED_FIELDS {
        let value = original
            .get(key)
            .ok_or_else(|| io::Error::other(format!("original fleet run is missing {key}")))?;
        admitted.insert(key.into(), value.clone());
    }
    Ok(Value::Object(admitted))
}

/// Recheck the fresh typed claim immediately before launch registration.
pub(super) fn recheck(cwd: &Path, admitted: &Value) -> io::Result<()> {
    recheck_with(cwd, admitted, check_writer_lanes)
}

/// Recheck the keys recorded in the prepared fleet launch with the supplied lane source.
pub(super) fn recheck_with(
    cwd: &Path,
    admitted: &Value,
    check: impl FnOnce(&Path, &[String], Option<&str>) -> io::Result<()>,
) -> io::Result<()> {
    let Some(keys) = admitted["item_keys"].as_array() else {
        return Ok(());
    };
    let keys: Vec<_> = keys
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    check(cwd, &keys, admitted["lane_override"].as_str())
}

/// Register the fleet child and retain the verified admission data from its launch.
pub(super) fn register(
    args: &Arguments,
    admission: &Admission,
    name: &str,
    host: &str,
    admitted: &Value,
) -> io::Result<Registered> {
    let state = spawner_state()?;
    let role = match args.role.rsplit('-').next().unwrap_or_default() {
        "writer" | "implement" => "implement",
        role @ ("fix" | "review" | "judge" | "research") => role,
        _ => "orchestrate",
    };
    let mut record = json!({
        "run_kind":"fleet-session", "fleet_session_name":name, "host":host, "role":role,
        "harness":"claude", "requested_model":args.model, "effort":args.effort,
        "item_key":admission.fields["card"],
    });
    for key in ADMITTED_FIELDS {
        if let Some(value) = admitted.get(key) {
            record[key] = value.clone();
        }
    }
    // The session that launched this one: completion events reach it by name. The
    // pattern is the Python twin `annotate_native` in spawner/notify.py.
    if let Some(parent) = args.option("parent").filter(|p| safe_name(p)) {
        record["parent_session"] = json!(parent);
    }
    Registered::start(state, record)
}

pub(crate) fn agent_roster() -> io::Result<Vec<Value>> {
    let output = process::capture(
        Command::new("claude").args(["agents", "--json", "--all"]),
        None,
        Duration::from_secs(5),
    )?;
    if !output.status.success() {
        return Err(io::Error::other("fleet agent roster failed"));
    }
    serde_json::from_slice(&output.stdout).map_err(io::Error::other)
}
