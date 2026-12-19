use crate::{
    adapter::Adapter,
    errors::{RefusalKind, ToolError},
};
use serde_json::{Map, Value};
use std::{path::Path, time::Duration};
#[path = "muse_placement.rs"]
mod muse_placement;
pub(crate) use muse_placement::probe;
use muse_placement::project_muse_plan;

pub(crate) type Args = Map<String, Value>;
/// Budget for the spawn adapter to return a placement receipt before any caller wait.
pub(crate) const SPAWN_ADMISSION_TIMEOUT_SECS: f64 = 380.0;

#[cfg(test)]
#[path = "placement_validation_tests.rs"]
mod validation_tests;

pub(crate) fn parameter(message: impl Into<String>) -> ToolError {
    ToolError::Refused {
        kind: RefusalKind::Parameter,
        message: message.into(),
        legs: vec![],
    }
}
fn strings(args: &Args, key: &str, flag: &str, out: &mut Vec<String>) -> Result<(), ToolError> {
    if let Some(value) = args.get(key) {
        let values = value
            .as_array()
            .filter(|v| v.iter().all(Value::is_string))
            .ok_or_else(|| parameter(format!("{key} must be an array of strings")))?;
        for value in values {
            out.extend([flag.into(), value.as_str().unwrap().into()]);
        }
    }
    Ok(())
}
fn boolean(args: &Args, key: &str, flag: &str, out: &mut Vec<String>) -> Result<(), ToolError> {
    if let Some(value) = args.get(key) {
        if value
            .as_bool()
            .ok_or_else(|| parameter(format!("{key} must be a bool")))?
        {
            out.push(flag.into());
        }
    }
    Ok(())
}
pub(crate) fn run(
    state: &Path,
    argv: Vec<String>,
    timeout: Duration,
    probe: bool,
) -> Result<String, ToolError> {
    let (code, bytes, line) = Adapter(state).run(&argv, timeout)?;
    let object = serde_json::from_slice::<Value>(&bytes)
        .ok()
        .filter(Value::is_object);
    let printed = || String::from_utf8_lossy(&bytes).trim().to_owned();
    match code {
        0 => object
            .map(|_| printed())
            .ok_or_else(|| ToolError::Internal("route adapter returned invalid output".into())),
        1 if probe => object.map(|_| printed()).ok_or_else(|| parameter(line)),
        1 => Err(ToolError::Value(line)),
        2 | 3 => Err(ToolError::Refused {
            kind: if code == 2 {
                RefusalKind::Spawn
            } else {
                RefusalKind::Benchmark
            },
            message: object
                .as_ref()
                .and_then(|value| value["error"].as_str())
                .filter(|_| {
                    code == 2
                        && argv
                            .windows(2)
                            .any(|pair| pair[0] == "--role" && pair[1] == "research")
                })
                .map(pg_worker_core::redact::redact)
                .unwrap_or_else(|| {
                    if line.is_empty() {
                        "spawn refused".into()
                    } else {
                        line
                    }
                }),
            legs: vec![],
        }),
        n => Err(ToolError::Internal(format!(
            "route adapter failed (exit {n})"
        ))),
    }
}
/// Prepare the card and arguments shared by the adapter's route and spawn verbs.
pub(crate) fn route_args(args: &Args) -> Result<Vec<String>, ToolError> {
    route_args_for_card(args, route_card(args)?)
}

/// Apply site policy and resolve a registered diff reference to an adapter checkout.
pub(crate) fn route_card(args: &Args) -> Result<Value, ToolError> {
    crate::leg_ref::check_review_role(args)?;
    let mut card = args
        .get("card")
        .ok_or_else(|| ToolError::Key("card".into()))?
        .clone();
    let lab = crate::lab::Lab::load().map_err(parameter)?;
    if lab.enabled {
        crate::lab::guard_prompt_with(&lab, &card, &crate::prompt::repos())?;
    }
    crate::lab::protect_card(&mut card, &lab)?;
    let reference = &card["diff_ref"];
    if reference.get("repo_id").is_some() {
        let diff = serde_json::from_value::<pg_worker_core::workspace::DiffRef>(reference.clone())
            .map_err(|_| parameter("invalid registered-repository diff_ref"))?;
        crate::prompt_git::validate(&diff)
            .map_err(|_| parameter("invalid registered-repository diff_ref"))?;
        let repos = crate::prompt::repos();
        let repo = repos
            .get(&diff.repo_id)
            .ok_or_else(|| parameter("unknown registered repository in diff_ref"))?;
        card["diff_ref"] = serde_json::json!({
            "repo": repo.root, "base": diff.base_sha, "head": diff.head_sha,
        });
        if let Some(paths) = diff.paths {
            card["diff_ref"]["paths"] = serde_json::json!(paths);
        }
    }
    Ok(card)
}

/// Serialize a resolved card with the requested routing options.
pub(crate) fn route_args_for_card(args: &Args, card: Value) -> Result<Vec<String>, ToolError> {
    let card = card.to_string();
    let role = args
        .get("role")
        .and_then(Value::as_str)
        .unwrap_or(if args.contains_key("role") {
            ""
        } else {
            "implement"
        });
    if !["implement", "review", "orchestrate", "research"].contains(&role) {
        return Err(parameter(
            "role must be implement, review, orchestrate or research",
        ));
    }
    let mut argv = vec![
        "route".into(),
        "--card".into(),
        card.clone(),
        "--role".into(),
        role.into(),
    ];
    strings(args, "writer_families", "--exclude-family", &mut argv)?;
    if let Some(value) = args.get("review_of") {
        argv.extend([
            "--review-of".into(),
            value
                .as_str()
                .ok_or_else(|| parameter("review_of must be a string"))?
                .into(),
        ]);
    }
    boolean(args, "require_bench", "--require-bench", &mut argv)?;
    if let Some(value) = args.get("bench_db") {
        argv.extend([
            "--bench-db".into(),
            value
                .as_str()
                .ok_or_else(|| parameter("bench_db must be a string"))?
                .into(),
        ]);
    }
    if card.len() > 24000 {
        return Err(parameter("card too large for the route adapter"));
    }
    argv.push("--json".into());
    Ok(argv)
}

/// Recover the interpreter for a locally supervised split from its private writer record.
pub(crate) fn split_review_python(
    state: &Path,
    card: &Value,
) -> Result<Option<pg_worker_core::writer_families::ReviewPython>, ToolError> {
    let Some(id) = card["native_writer_run"]
        .as_str()
        .filter(|_| card["review_parts"] == true && card["review_checkout"].is_string())
    else {
        return Ok(None);
    };
    let unavailable = |detail: &str| parameter(format!("review_interpreter_unavailable: {detail}"));
    let directory = pg_worker_core::run::record::run_dir(state, id)
        .map_err(|_| unavailable("invalid split writer run"))?;
    let writer = crate::records::read_record_file(&directory.join("record.json"))?;
    let head = &card["diff_ref"]["head"];
    if writer["run_kind"] != "native-codex"
        || writer["run_id"] != id
        || writer["cwd"] != card["review_checkout"]
        || writer["repo"] != card["diff_ref"]["repo"]
        || !head.is_string()
        || (&writer["review_ready"]["head"] != head && &writer["fast_checks"]["head"] != head)
    {
        return Err(unavailable(
            "split review differs from the owning writer record",
        ));
    }
    if !writer["review_python"].is_object() {
        return Err(unavailable("no saved interpreter pin"));
    }
    let repo = writer["repo"]
        .as_str()
        .ok_or_else(|| unavailable("missing owning repo"))?;
    let python =
        crate::native_writer_host::configured_review_python(&writer, Path::new(repo), state, id)
            .map_err(|reason| unavailable(&reason))?;
    Ok(Some(python))
}

pub(crate) fn route(state: &Path, args: &Args) -> Result<String, ToolError> {
    let text = route_plan(state, args)?;
    let role = args
        .get("role")
        .and_then(Value::as_str)
        .unwrap_or("implement");
    crate::route_utility_shadow::record(state, role, &text);
    Ok(text)
}
/// Select the local route and apply host-specific review evidence.
fn route_plan(state: &Path, args: &Args) -> Result<String, ToolError> {
    crate::card_sandbox::check(args)?;
    let args = &crate::leg_ref::admit(&crate::leg_ref::AdapterCatalog::new(state), args)?;
    let native_muse = std::env::var_os("PG_SPAWND_ADAPTER").is_none();
    let role = args
        .get("role")
        .and_then(Value::as_str)
        .unwrap_or("implement");
    let installed = (native_muse || crate::muse::pinned(args))
        && crate::muse::role_allowed(role)
        && crate::muse::executable().is_some();
    let native_pair = installed
        && args.get("role") == Some(&Value::from("review"))
        && args["card"]["required_review_pair"] == true
        && args["card"]["review_parts"] != true;
    let mut card = route_card(args)?;
    if native_pair {
        // The legacy planner supplies admitted candidates for the native pair.
        card["required_review_pair"] = Value::Bool(false);
        card["repository_review_required"] = Value::Bool(true);
    }
    let mut argv = route_args_for_card(args, card)?;
    let fallback = std::env::current_dir().map_err(|e| ToolError::Internal(e.to_string()))?;
    let repo = args["card"]
        .get("repo")
        .or_else(|| args["card"].get("cwd"))
        .or_else(|| args["card"]["diff_ref"].get("repo"))
        .and_then(Value::as_str)
        .map(Path::new)
        .unwrap_or(&fallback);
    let mode = crate::work_mode_config::configured_mode(repo).map_err(parameter)?;
    if mode == pg_worker_core::work_mode::WorkMode::Auto {
        argv.push("--writer-snapshot".into());
    }
    crate::place::observe_route(
        state,
        args.get("role")
            .and_then(Value::as_str)
            .unwrap_or("implement"),
    );
    let prepared = run(state, argv, Duration::from_secs(30), false)?;
    let text = if native_muse || crate::muse::pinned(args) {
        let plan: Value =
            serde_json::from_str(&prepared).map_err(|_| parameter("invalid route plan"))?;
        let request = Value::Object(args.clone());
        let request = if installed {
            crate::launch::with_head_writers(&request, &crate::prompt::repos())?
        } else {
            request
        };
        project_muse_plan(
            plan,
            request.as_object().unwrap(),
            installed,
            native_pair,
            || {
                // Reapply the legacy pair policy when native Muse was ineligible.
                let mut legacy = route_args(args)?;
                if mode == pg_worker_core::work_mode::WorkMode::Auto {
                    legacy.push("--writer-snapshot".into());
                }
                run(state, legacy, Duration::from_secs(30), false)
            },
        )?
    } else {
        prepared
    };
    let text = crate::cli_review::select(args, text)?;
    let lab = crate::lab::Lab::load().map_err(parameter)?;
    let text = if lab.enabled {
        let repos = crate::prompt::repos();
        let mut route: Value = serde_json::from_str(&text)
            .map_err(|_| ToolError::Internal("invalid route plan".into()))?;
        crate::lab::guard_route(&lab, crate::lab::repo(&args["card"], &repos), &mut route)?;
        route.to_string()
    } else {
        text
    };
    let text = resolve_work_mode(mode, &text)?;
    if args.get("role").and_then(Value::as_str) != Some("review") {
        return Ok(text);
    }
    let mut plan: Value = serde_json::from_str(&text)
        .map_err(|_| ToolError::Internal("invalid review plan".into()))?;
    if !plan["legs"].is_array() {
        return Ok(text);
    }
    for key in ["legs", "review_seats"] {
        for leg in plan[key].as_array_mut().into_iter().flatten() {
            bind_review_limits(leg);
        }
    }
    bind_review_limits(&mut plan["first_leg"]);

    let records = crate::records::list_runs(state);
    crate::seat_admission::report_usage(&mut plan, &records);
    if args.contains_key("leg") || crate::muse::pinned(args) {
        return Ok(plan.to_string());
    }
    crate::review_health::suppress_silent(
        &mut plan,
        &records,
        pg_worker_core::run::finalize::now(),
    );
    crate::review_health::demote(state, &mut plan, &records);
    Ok(plan.to_string())
}

/// Record the catalog ceilings in each routed review leg.
fn bind_review_limits(leg: &mut Value) {
    if leg.is_object() {
        leg["review_limits"] = serde_json::json!(
            pg_worker_core::review_leg_limits::ReviewLegLimits::for_leg(leg)
        );
    }
}

fn resolve_work_mode(
    mode: pg_worker_core::work_mode::WorkMode,
    text: &str,
) -> Result<String, ToolError> {
    use pg_worker_core::{
        work_mode::WorkMode,
        work_mode_auto::{resolve, WriterLeg},
    };
    let mut plan: Value = serde_json::from_str(text)
        .map_err(|_| ToolError::Internal("invalid work mode route".into()))?;
    let snapshot = plan
        .as_object_mut()
        .unwrap()
        .remove("work_mode_writer_legs");
    let legs: Vec<WriterLeg> = if mode == WorkMode::Auto {
        serde_json::from_value(snapshot.ok_or_else(|| parameter("missing writer snapshot"))?)
            .map_err(|_| parameter("invalid writer snapshot"))?
    } else {
        vec![]
    };
    let result = resolve(mode, &legs);
    plan["work_mode"] = serde_json::to_value(result.work_mode).unwrap();
    plan["work_mode_reason"] = Value::String(result.work_mode_reason);
    Ok(plan.to_string())
}
/// Validate the native card's whole scope before using the shared RAM/SSH admission.
pub(crate) fn native_spawn(state: &Path, args: &Args) -> Result<Value, ToolError> {
    crate::card_sandbox::check(args)?;
    crate::spawn::validate(args)?;
    if !args["card"]
        .get("repo")
        .and_then(Value::as_str)
        .is_some_and(|repo| !repo.trim().is_empty() && Path::new(repo).is_absolute())
    {
        return Err(parameter("native-codex requires an absolute card.repo"));
    }
    if args.get("dry_run") == Some(&Value::Bool(true)) {
        return Err(parameter("native-codex dry_run is not supported"));
    }
    if args.get("cwd").is_some_and(|v| !v.is_null())
        || args["card"].get("cwd").is_some()
        || args.get("run_worktree") == Some(&Value::Bool(true))
    {
        return Err(parameter("native-codex owns its worktree; use card.repo"));
    }
    if args.get("role").is_some_and(|role| role != "implement") {
        return Err(parameter("native-codex requires implement role"));
    }
    crate::native_writer_host::check_launch_card(&args["card"]).map_err(parameter)?;
    let extra =
        crate::lane_admit::card_keys(&args["card"], std::env::var("PLANGRAPH_SPAWN_ITEM").ok());
    let keys = pg_spawnd::lane_guard::launch_keys(args["prompt"].as_str().unwrap(), &extra)
        .map_err(parameter)?;
    crate::native_batch_admission::check(state, &args["card"], &keys)?;
    native_spawn_after_admission(
        state,
        args,
        &keys,
        |launch| spawn_adapter(state, launch, Vec::new()),
        |mut record, wait| {
            crate::run_owner_client::wait_spawn(state, &mut record, Duration::from_secs_f64(wait))?;
            Ok(record)
        },
    )
}

/// Hold the scope through placement acknowledgement, then wait for the run independently.
fn native_spawn_after_admission(
    state: &Path,
    args: &Args,
    keys: &[String],
    launch: impl FnOnce(&Args) -> Result<Value, ToolError>,
    wait_for_run: impl FnOnce(Value, f64) -> Result<Value, ToolError>,
) -> Result<Value, ToolError> {
    let (wait, _) = spawn_budget(args)?;
    let mut launch_args = args.clone();
    launch_args.remove("wait_seconds");
    let (_, acknowledgement) = spawn_budget(&launch_args)?;
    let admission = crate::native_batch_admission::reserve(
        state,
        &args["card"],
        keys,
        acknowledgement.saturating_add(Duration::from_secs(5)),
    )?;
    crate::native_batch_admission::check(state, &args["card"], keys)?;
    let record = launch(&launch_args)?;
    drop(admission);
    if wait > 0.0 && !crate::runs::terminal(&record) {
        return wait_for_run(record, wait);
    }
    Ok(record)
}

/// Explicit writer checkouts use the same admission and SSH transfer as the spawn CLI.
pub(crate) fn checkout_spawn(state: &Path, args: &Args) -> Result<Value, ToolError> {
    crate::card_sandbox::check(args)?;
    let args = crate::leg_ref::admit(&crate::leg_ref::AdapterCatalog::new(state), args)?;
    crate::spawn::validate(&args)?;
    let cwd = args
        .get("cwd")
        .and_then(Value::as_str)
        .or_else(|| args["card"]["cwd"].as_str());
    if args.get("dry_run") != Some(&Value::Bool(true))
        && cwd
            .map(Path::new)
            .is_some_and(crate::base_admission::checkout_lacks_origin)
    {
        return Err(ToolError::Refused {
            kind: RefusalKind::Base(crate::base_admission::NO_ORIGIN_MAIN),
            message: crate::base_admission::MISSING_MAIN.into(),
            legs: vec![],
        });
    }
    let mut flags = Vec::new();
    if let Some(cwd) = args.get("cwd").filter(|cwd| !cwd.is_null()) {
        flags.extend([
            "--cwd".into(),
            cwd.as_str()
                .ok_or_else(|| parameter("cwd must be a string"))?
                .into(),
        ]);
    }
    if let Some(leg) = args.get("leg").filter(|leg| !leg.is_null()) {
        flags.extend([
            "--leg".into(),
            leg.as_str()
                .ok_or_else(|| parameter("leg must be a string"))?
                .into(),
        ]);
    }
    for (key, flag) in [
        ("dry_run", "--dry-run"),
        ("run_worktree", "--run-worktree"),
        ("no_fallthrough", "--no-fallthrough"),
    ] {
        boolean(&args, key, flag, &mut flags)?;
    }
    spawn_adapter(state, &args, flags)
}

/// Admit through the compatibility adapter and then wait on the dispatcher owner view.
fn spawn_adapter(state: &Path, args: &Args, flags: Vec<String>) -> Result<Value, ToolError> {
    let prompt = args
        .get("prompt")
        .and_then(Value::as_str)
        .ok_or_else(|| parameter("prompt must be a string"))?;
    let mut argv = route_args(args)?;
    argv[0] = "spawn".into();
    argv.extend(flags);
    let (wait, _) = spawn_budget(args)?;
    argv.extend(["--".into(), prompt.into()]);
    // The origin may wait five minutes for a worker before returning a receipt.
    let mut record = native_call(state, &argv, Duration::from_secs(380))?;
    crate::run_owner_client::wait_spawn(state, &mut record, Duration::from_secs_f64(wait))?;
    Ok(record)
}
fn native_call(state: &Path, argv: &[String], timeout: Duration) -> Result<Value, ToolError> {
    let (code, bytes, line) = Adapter(state).run(argv, timeout)?;
    serde_json::from_slice::<Value>(&bytes)
        .ok()
        .filter(|record| record["run_id"].is_string())
        .ok_or_else(|| match code {
            2 | 3 => ToolError::Refused {
                kind: match (code, crate::lane_admit::refusal_reason(&line)) {
                    (2, Some(reason)) => RefusalKind::Lane(reason),
                    (2, None) => RefusalKind::Spawn,
                    _ => RefusalKind::Benchmark,
                },
                message: if line.is_empty() {
                    "spawn refused".into()
                } else {
                    line
                },
                legs: vec![],
            },
            1 => ToolError::Value(line),
            _ => ToolError::Internal(format!("native operation returned no run record: {line}")),
        })
}
/// The Python owner already handles target-host refresh and proven cancellation.
pub(crate) fn owner_control(state: &Path, record: &Value, verb: &str) -> Result<Value, ToolError> {
    if !["result", "cancel"].contains(&verb) {
        return Err(parameter("invalid run control verb"));
    }
    let id = record["run_id"]
        .as_str()
        .filter(|id| pg_worker_core::run::record::valid_run_id(id))
        .ok_or_else(|| parameter("invalid run id"))?;
    let result = native_call(state, &[verb.into(), id.into()], Duration::from_secs(30))?;
    if result["run_id"] != id || result["run_kind"] != record["run_kind"] {
        return Err(ToolError::Internal(
            "spawn owner returned a different run".into(),
        ));
    }
    Ok(result)
}

/// Use the adapter's acknowledgement budget when serializing overlapping launches.
fn spawn_budget(args: &Args) -> Result<(f64, Duration), ToolError> {
    let wait = args
        .get("wait_seconds")
        .map(|wait| {
            wait.as_f64()
                .filter(|n| *n >= 0.0)
                .ok_or_else(|| parameter("wait_seconds must be a number >= 0"))
        })
        .transpose()?
        .unwrap_or(0.0);
    let timeout = Duration::try_from_secs_f64(SPAWN_ADMISSION_TIMEOUT_SECS + wait)
        .map_err(|_| parameter("wait_seconds exceeds the supported adapter duration"))?;
    Ok((wait, timeout))
}

/// A long caller wait cannot retain an acknowledged launch's admission lock.
#[test]
fn alpha_regression_native_ack_releases_scope_before_wait() {
    let state = tempfile::tempdir().unwrap();
    let args = serde_json::json!({"card":{},"wait_seconds":600.0});
    let keys = ["demo:ONE".to_owned()];
    let result = native_spawn_after_admission(
        state.path(),
        args.as_object().unwrap(),
        &keys,
        |launch| {
            assert!(!launch.contains_key("wait_seconds"));
            assert!(crate::native_batch_admission::reserve(
                state.path(),
                &args["card"],
                &keys,
                Duration::ZERO
            )
            .is_err());
            Ok(serde_json::json!({"run_id":"run-fixture","status":"running"}))
        },
        |record, wait| {
            assert_eq!(wait, 600.0);
            let _successor = crate::native_batch_admission::reserve(
                state.path(),
                &args["card"],
                &keys,
                Duration::ZERO,
            )?;
            Ok(record)
        },
    )
    .map_err(|error| error.into_error_data().message)
    .unwrap();
    assert_eq!(result["run_id"], "run-fixture");
}
