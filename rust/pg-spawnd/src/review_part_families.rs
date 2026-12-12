//! Run independent family slots through the ordinary spawner and the part executor.
use crate::{
    errors::ToolError,
    placement::{parameter, Args},
    runs::Runs,
};
use serde_json::{json, Value};
use std::path::Path;

/// Start the required family slots together, carrying each executor receipt intact.
pub(crate) fn dispatch(
    state: &Path,
    args: &Args,
    host: &str,
    runs: &Runs,
    route: &Value,
) -> Result<Value, ToolError> {
    use pg_worker_core::review_split as core;
    let mut seat_plans = crate::seat_fallback::seat_plans(route).map_err(|error| {
        parameter(format!(
            "verdict=MISSING second family: {}",
            error.into_error_data().message
        ))
    })?;
    if args.get("no_fallthrough") != Some(&json!(true)) {
        for plan in &mut seat_plans {
            add_family_alternates(plan, route);
        }
    }
    let legs: Vec<_> = seat_plans
        .iter()
        .flat_map(|plan| plan["legs"].as_array().into_iter().flatten().cloned())
        .collect();
    let mut scopes = crate::review_part_scope::joint_plan(args, &legs)?;
    let cwd = args["card"]["review_checkout"]
        .as_str()
        .map(Path::new)
        .filter(|cwd| cwd.is_absolute())
        .ok_or_else(|| parameter("split review requires a checkout"))?;
    if crate::cli_review::git(cwd, &["rev-parse", "HEAD"])? != scopes.plan.manifest.head
        || !crate::cli_review::git(cwd, &["status", "--porcelain", "--untracked-files=no"])?
            .is_empty()
    {
        return Err(parameter("split review checkout does not match its head"));
    }
    if let Some(previous) = args["card"]["review_previous_head"]
        .as_str()
        .filter(|head| pg_worker_core::lane_delete::valid_sha(head))
    {
        if crate::cli_review::git(
            cwd,
            &[
                "merge-base",
                "--is-ancestor",
                previous,
                &scopes.plan.manifest.head,
            ],
        )
        .is_ok()
        {
            if let Some(history) = core::read_review_history(state, previous).map_err(parameter)? {
                scopes.reused = core::reusable_part_receipts(&scopes.plan.manifest, &history);
            }
        }
    }
    let scopes = &scopes;
    let groups = std::thread::scope(|thread| {
        let handles: Vec<_> = seat_plans
            .into_iter()
            .map(|route| {
                thread.spawn(move || {
                    let dry = args.get("dry_run") == Some(&json!(true));
                    crate::review_part_executor::run(
                        runs,
                        state,
                        args,
                        host,
                        &json!("review"),
                        &route,
                        &route["first_leg"],
                        cwd,
                        dry,
                        scopes,
                        &mut |state, request| {
                            crate::launch::LaunchAdapter::from_env().request(
                                state,
                                request,
                                std::time::Duration::from_secs(30),
                            )
                        },
                    )
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| {
                handle
                    .join()
                    .map_err(|_| parameter("review family dispatcher failed"))?
            })
            .collect::<Result<Vec<_>, _>>()
    })?;
    let manifest = &groups[0]["manifest"];
    if !manifest.is_object() || groups.iter().any(|group| group["manifest"] != *manifest) {
        return Err(parameter("review families returned different manifests"));
    }
    let seats: Vec<_> = groups
        .iter()
        .flat_map(|group| group["seats"].as_array().into_iter().flatten())
        .cloned()
        .collect();
    let reused: Vec<_> = groups
        .iter()
        .flat_map(|group| group["reused"].as_array().into_iter().flatten())
        .cloned()
        .collect();
    let mut result = json!({
        "seat_group": groups[0]["seat_group"],
        "manifest":manifest, "manifest_digest":groups[0]["manifest_digest"],
        "receipt_run_id":seats.iter().find(|seat| seat["review_group"]["name"] == "integration").map(|seat| &seat["run_id"]),
        "family_groups":groups, "seats":seats, "reused":reused,
        "status":"failed", "passed":false, "verdict":"FAIL",
        "reason":"review_parts_incomplete"
    });
    if args.get("dry_run") == Some(&json!(true)) {
        result["status"] = json!("dry_run");
        return Ok(result);
    }
    let writers: Vec<_> = args
        .get("writer_families")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    let head = &scopes.plan.manifest.head;
    let verdict = core::validate_review_join(&result, head, &writers).map_err(parameter)?;
    result["verdict"] = json!(verdict.as_str());
    core::save_review_history(state, &result, head).map_err(parameter)?;
    if verdict == core::SeatVerdict::Pass {
        core::publish_review_join(state, &result, head).map_err(parameter)?;
        crate::review_part_keeper::publish_anchor(state, &result)?;
        result["status"] = json!("completed");
        result["passed"] = json!(true);
        result["reason"] = Value::Null;
        crate::review_part_shadow::start(state, args, host, runs, route, &result);
    }
    Ok(result)
}

/// Keep only routed repository-capable replacements from the same required review slot.
fn add_family_alternates(plan: &mut Value, route: &Value) {
    let selected = &plan["first_leg"];
    let Some(id) = selected["id"].as_str() else {
        return;
    };
    let Some((choices, _)) = pg_worker_core::review_split::REQUIRED_LEGS
        .iter()
        .find(|(choices, _)| choices.contains(&id))
    else {
        return;
    };
    let candidates = route["legs"].as_array().into_iter().flatten();
    let alternatives = choices
        .iter()
        .skip_while(|&&candidate| candidate != id)
        .skip(1)
        .filter_map(|&id| {
            candidates
                .clone()
                .find(|leg| leg["id"] == id && leg["tool_mode"] == "tools")
        });
    plan["legs"] = json!(std::iter::once(selected)
        .chain(alternatives)
        .collect::<Vec<_>>());
}
