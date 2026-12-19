//! Muse route projection and the native leg probe merged with the legacy adapter.
use super::{boolean, parameter, run, strings, Args};
use crate::errors::ToolError;
use serde_json::Value;
use std::{path::Path, time::Duration};

/// Project the Muse leg and ask for the unmodified pair only when native Muse is ineligible.
pub(super) fn project_muse_plan(
    mut plan: Value,
    args: &Args,
    installed: bool,
    native_pair: bool,
    legacy_pair: impl FnOnce() -> Result<String, ToolError>,
) -> Result<String, ToolError> {
    crate::muse::extend_route(&mut plan, args, installed);
    if crate::muse::pinned(args) && !crate::muse::is_muse(&plan["first_leg"]) {
        return Err(parameter("pinned Muse leg is unavailable"));
    }
    if native_pair
        && !plan["review_seats"]
            .as_array()
            .into_iter()
            .flatten()
            .any(crate::muse::is_muse)
    {
        legacy_pair()
    } else {
        Ok(plan.to_string())
    }
}

pub(crate) fn probe(state: &Path, args: &Args) -> Result<String, ToolError> {
    let executable = (crate::muse::role_allowed("review")
        || crate::muse::role_allowed("implement"))
    .then(crate::muse::executable)
    .flatten();
    probe_with(args, executable, |argv, timeout| {
        run(state, argv, timeout, true)
    })
}

/// Combine the installed native Muse probe with the legacy adapter's probe rows.
fn probe_with(
    args: &Args,
    muse: Option<std::path::PathBuf>,
    legacy_probe: impl FnOnce(Vec<String>, Duration) -> Result<String, ToolError>,
) -> Result<String, ToolError> {
    crate::leg_ref::check_review_role(args)?;
    let mut argv = vec!["probe".into()];
    let mut legacy = args.clone();
    let explicit = legacy
        .get_mut("leg")
        .and_then(Value::as_array_mut)
        .map(|ids| {
            let before = ids.len();
            ids.retain(|id| id != &crate::muse::leg()["id"]);
            (ids.len() < before, ids.is_empty())
        });
    strings(&legacy, "leg", "--leg", &mut argv)?;
    boolean(args, "all_writers", "--all-writers", &mut argv)?;
    let mut timeout = 30.0;
    if let Some(value) = args.get("timeout") {
        let n = value
            .as_f64()
            .filter(|n| *n > 0.0)
            .ok_or_else(|| parameter("timeout must be a number > 0"))?;
        timeout = (n + 15.0).clamp(30.0, 600.0);
        argv.extend(["--timeout".into(), value.to_string()]);
    }
    argv.push("--json".into());
    let requested = explicit.is_some_and(|(native, _)| native)
        || (muse.is_some()
            && (args.get("all_writers") == Some(&Value::Bool(true))
                || args
                    .get("leg")
                    .and_then(Value::as_array)
                    .is_none_or(Vec::is_empty)));
    let printed =
        if explicit == Some((true, true)) && args.get("all_writers") != Some(&Value::Bool(true)) {
            r#"{"ok":true,"probes":[]}"#.to_owned()
        } else {
            legacy_probe(argv, Duration::from_secs_f64(timeout))?
        };
    if !requested {
        return Ok(printed);
    }
    let mut result: Value =
        serde_json::from_str(&printed).map_err(|_| parameter("invalid probe response"))?;
    if !result["probes"].is_array() && !explicit.is_some_and(|(native, _)| native) {
        return Ok(printed);
    }
    {
        let probe = crate::muse::probe_executable(
            muse,
            Duration::from_secs_f64(
                args.get("timeout")
                    .and_then(Value::as_f64)
                    .unwrap_or(15.0)
                    .min(585.0),
            ),
        );
        result["ok"] = Value::Bool(result["ok"] == true && probe["ok"] == true);
        result["probes"]
            .as_array_mut()
            .ok_or_else(|| parameter("invalid probe rows"))?
            .push(probe);
    }
    Ok(result.to_string())
}

#[cfg(test)]
#[path = "muse_placement_tests.rs"]
mod muse_tests;
