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
    let candidates = route["legs"]
        .as_array()
        .ok_or_else(|| parameter("review route has no legs"))?;
    let required = ["muse", "subq"];
    let families = required
        .iter()
        .map(|family| {
            candidates
                .iter()
                .find(|leg| leg["family"] == *family)
                .cloned()
                .ok_or_else(|| parameter(format!("no admitted {family} reviewer for split scopes")))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let scopes = crate::review_part_scope::joint_plan(args, &families)?;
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
    let scopes = &scopes;
    let groups = std::thread::scope(|thread| {
        let handles: Vec<_> = families
            .into_iter()
            .map(|leg| {
                let mut route = route.clone();
                route["first_leg"] = leg.clone();
                thread.spawn(move || {
                    let dry = args.get("dry_run") == Some(&json!(true));
                    crate::review_part_executor::run(
                        runs,
                        state,
                        args,
                        host,
                        &json!("review"),
                        &route,
                        &leg,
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
    Ok(json!({
        "seat_group": groups[0]["seat_group"],
        "manifest":manifest, "manifest_digest":groups[0]["manifest_digest"],
        "family_groups":groups, "seats":seats,
        "status":"failed", "passed":false, "verdict":"FAIL",
        "reason":"review_parts_need_family_join"
    }))
}
