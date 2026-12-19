//! Fleet session registration and roster evidence for lifecycle recovery.

use super::{arguments::Arguments, placement::Host, policy::Admission, process};
use crate::external_run::Registered;
use crate::lane_launch::{admit_launch, check_keeper_lanes, reserve_launch, LaunchRequest};
use pg_worker_core::{lockfile::LockGuard, turn_budget::safe_name};
use serde_json::{json, Value};
use std::{
    borrow::Cow,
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
pub(super) fn fresh_prompt(
    prompt: &Path,
    cwd: &Path,
    role: &str,
    card: Option<&str>,
    reason: Option<&str>,
) -> io::Result<(String, Value)> {
    let card_keys = card
        .filter(|key| crate::lane_guard::valid_key(key))
        .map(str::to_owned)
        .into_iter()
        .collect::<Vec<_>>();
    fresh_prompt_under(
        prompt,
        cwd,
        is_writer(role),
        &card_keys,
        reason,
        |_, _, _| Ok(()),
    )
}

/// Validate typed membership before handing out the writer brief.
#[cfg(test)]
pub(super) fn fresh_prompt_with(
    prompt: &Path,
    cwd: &Path,
    check: impl FnOnce(&Path, &[String], Option<&str>) -> io::Result<()>,
) -> io::Result<(String, Value)> {
    fresh_prompt_under(prompt, cwd, false, &[], None, check)
}

/// Parse the exact assignment before rendering or applying an explicit override reason.
fn fresh_prompt_under(
    prompt: &Path,
    cwd: &Path,
    writer: bool,
    card_keys: &[String],
    reason: Option<&str>,
    check: impl FnOnce(&Path, &[String], Option<&str>) -> io::Result<()>,
) -> io::Result<(String, Value)> {
    let text = super::paths::read_text(prompt)?;
    let cwd = cwd.canonicalize()?;
    let (brief, batch) =
        crate::batch_writer_brief::render_input(&text, &cwd).map_err(io::Error::other)?;
    let Some(batch) = batch else {
        let fields = if writer {
            let keys =
                crate::lane_guard::launch_keys(&text, card_keys).map_err(io::Error::other)?;
            json!({"item_keys":keys, "lane_override":reason})
        } else {
            json!({})
        };
        return Ok((render_plain(&text, &cwd, writer)?, fields));
    };
    let base = pin_base(&cwd, &batch.base)?;
    let keys = crate::lane_guard::canonical_keys(batch.item_keys.iter().chain(card_keys));
    let reason = reason.or(batch.lane_override.as_deref());
    check(&cwd, &keys, reason)?;
    let admitted = json!({
        "item_keys":keys, "lane_override":reason, "admitted_base":base,
        "brief_path":prompt.canonicalize()?, "cwd":cwd,
    });
    Ok((super::compose_batch(&brief), admitted))
}

/// Label a plain brief with the host executing its tests and builds.
pub(super) fn plain_writer_prompt(text: &str, cwd: &Path) -> io::Result<String> {
    let host = crate::host_policy::test_build_host();
    crate::batch_writer_brief::render_for_host(text, cwd, &host).map_err(io::Error::other)
}

/// Apply the fleet writer header when a plain writer explicitly selects merge mode.
fn render_plain(text: &str, cwd: &Path, writer: bool) -> io::Result<String> {
    if !writer {
        return Ok(text.to_owned());
    }
    let brief = plain_writer_prompt(text, cwd)?;
    Ok(if crate::role_header::merge_writer_body(text).is_some() {
        super::compose_batch(&brief)
    } else {
        brief
    })
}

/// Re-render an existing writer brief during a respawn without a new lane admission.
pub(super) fn read_writer_prompt(path: &Path, role: &str, cwd: &Path) -> io::Result<String> {
    let text = super::paths::read_text(path)?;
    match crate::batch_writer_brief::render_in(&text, cwd).map_err(io::Error::other)? {
        Cow::Borrowed(_) if is_writer(role) => render_plain(&text, cwd, true),
        Cow::Borrowed(_) => Ok(text),
        Cow::Owned(brief) => Ok(super::compose_batch(&brief)),
    }
}

/// Match the writer role stored in the lifecycle record.
fn is_writer(role: &str) -> bool {
    matches!(role.rsplit('-').next(), Some("writer" | "implement"))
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
        let fields = ["item_keys", "lane_override"]
            .into_iter()
            .filter_map(|key| {
                original
                    .get(key)
                    .map(|value| (key.to_owned(), value.clone()))
            })
            .collect();
        return Ok(Value::Object(fields));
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

/// Check the assignment and reserve it until the run record is published.
pub(super) fn reserve(
    state: &Path,
    admitted: &Value,
    args: &Arguments,
) -> io::Result<Option<LockGuard>> {
    if args.respawn {
        return Ok(None);
    }
    reserve_with(
        state,
        Path::new(&args.cwd),
        admitted,
        args.dry,
        crate::lane_keeper::admit,
    )
}

/// Preview without writes, or hold admission across the host check, Keeper check, and registration.
pub(super) fn reserve_with(
    state: &Path,
    cwd: &Path,
    admitted: &Value,
    dry: bool,
    keeper: impl FnOnce(
        &[String],
        Option<&Path>,
        Option<&str>,
    ) -> Result<bool, crate::lane_guard::Refusal>,
) -> io::Result<Option<LockGuard>> {
    let mut guard = None;
    recheck_with(cwd, admitted, |repo, keys, reason| {
        if !dry && !keys.is_empty() {
            guard = Some(reserve_launch(state)?);
        }
        let result = admit_launch(&LaunchRequest {
            prompt: "",
            extra: keys,
            state,
        })
        .and_then(|keys| check_keeper_lanes(Some(repo), &keys, reason, keeper));
        result
            .map(|_| ())
            .map_err(|error| io::Error::other(error.message))
    })?;
    Ok(guard)
}

/// Extract the admission inputs retained in a prepared launch.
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
    state: &Path,
    args: &Arguments,
    admission: &Admission,
    name: &str,
    host: &Host,
    admitted: &Value,
) -> io::Result<Registered> {
    let role = match args.role.rsplit('-').next().unwrap_or_default() {
        "writer" | "implement" => "implement",
        role @ ("fix" | "review" | "judge" | "research") => role,
        _ => "orchestrate",
    };
    let mut record = json!({
        "run_kind":"fleet-session", "fleet_session_name":name, "host":host.name(), "role":role,
        "harness":"claude", "requested_model":args.model, "effort":args.effort,
        "item_key":admission.fields["card"],
    });
    if let Some(reason) = host.reason() {
        record["placement_reason"] = json!(reason);
    }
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
    Registered::start(state.to_owned(), record)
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
