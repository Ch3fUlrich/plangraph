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
    let text = super::paths::read_text(prompt)?;
    let cwd = cwd.canonicalize()?;
    let (brief, batch) =
        crate::batch_writer_brief::render_input(&text, &cwd).map_err(io::Error::other)?;
    let Some(batch) = batch else {
        return Ok((text, json!({})));
    };
    let base = pin_base(&cwd, &batch.base)?;
    let admitted = json!({
        "item_keys":batch.item_keys, "lane_override":batch.lane_override, "admitted_base":base,
        "brief_path":prompt.canonicalize()?, "cwd":cwd,
    });
    Ok((super::compose_batch(&brief), admitted))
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
