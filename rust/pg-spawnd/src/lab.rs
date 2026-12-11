//! Admit only lab-compatible routes and prevent denied data from reaching prompt assembly.
use crate::{
    errors::ToolError,
    placement::{parameter, Args},
};
pub(crate) use pg_worker_core::lab_profile::Lab;
use pg_worker_core::{hosts::RepoEntry, workspace::DiffRef};
use serde_json::Value;
use std::{collections::BTreeMap, path::Path};

const NO_TRAIN: &str = "lab profile requires an explicitly non-training route";

/// Resolve the same registered root used for prompt reads, or treat a missing root as private.
pub(crate) fn repo<'a>(
    card: &'a Value,
    repos: &'a BTreeMap<String, RepoEntry>,
) -> Option<&'a Path> {
    if let Some(id) = card["diff_ref"]["repo_id"]
        .as_str()
        .or_else(|| card["workspace"]["repo_id"].as_str())
    {
        return repos.get(id).map(|entry| Path::new(&entry.root));
    }
    card["repo"]
        .as_str()
        .or_else(|| card["diff_ref"]["repo"].as_str())
        .map(Path::new)
}

/// Add the existing planner privacy constraint before ranking to preserve the normal fallback order.
pub(crate) fn protect_card(card: &mut Value, lab: &Lab) -> Result<(), ToolError> {
    if lab.enabled && lab.private(repo(card, &crate::prompt::repos())) {
        let mut tags = match &card["risk_tags"] {
            Value::Null => Vec::new(),
            Value::Array(tags) => tags.clone(),
            _ => return Err(parameter("lab profile requires risk_tags to be an array")),
        };
        if !tags.iter().any(|tag| tag == "secrets") {
            tags.push(Value::from("secrets"));
        }
        card["risk_tags"] = Value::Array(tags);
    }
    Ok(())
}

/// Verify the selected leg and remove restricted candidates even for explicit or fallback routes.
pub(crate) fn guard_route(
    lab: &Lab,
    repo: Option<&Path>,
    plan: &mut Value,
) -> Result<(), ToolError> {
    if lab.private(repo) {
        if !plan["first_leg"].is_null() {
            guard_leg(lab, repo, &plan["first_leg"])?;
        }
        for field in ["legs", "review_seats", "work_mode_writer_legs"] {
            if let Some(legs) = plan[field].as_array_mut() {
                legs.retain(non_training);
            }
        }
    }
    Ok(())
}

/// A true or unclassified training flag cannot authorize a private lab session.
pub(crate) fn guard_leg(lab: &Lab, repo: Option<&Path>, leg: &Value) -> Result<(), ToolError> {
    if lab.private(repo) && !non_training(leg) {
        return Err(parameter(NO_TRAIN));
    }
    Ok(())
}

/// Accept the catalog's explicit non-training classification.
fn non_training(leg: &Value) -> bool {
    leg["trains_on_data"].as_bool() == Some(false)
}

/// Refuse denied file inputs before the adapter or a Rust prompt builder can read any contents.
pub(crate) fn guard_prompt(args: &Args) -> Result<(), ToolError> {
    let profile = Lab::load().map_err(parameter)?;
    if profile.enabled {
        let card = args
            .get("card")
            .ok_or_else(|| parameter("lab prompt requires a card"))?;
        guard_prompt_with(&profile, card, &crate::prompt::repos())?;
    }
    Ok(())
}

/// Check explicit paths and every path in a registered diff, including removed and renamed paths.
pub(crate) fn guard_prompt_with(
    lab: &Lab,
    card: &Value,
    repos: &BTreeMap<String, RepoEntry>,
) -> Result<(), ToolError> {
    if !lab.enabled {
        return Ok(());
    }
    let reference = &card["diff_ref"];
    let check = |path: &str| {
        if lab.denies(Path::new(path)) {
            return Err(parameter("lab prompt refused a denied data path"));
        }
        Ok(())
    };
    for list in [&card["files"], &card["paths"], &reference["paths"]] {
        if let Some(paths) = list.as_array() {
            paths.iter().filter_map(Value::as_str).try_for_each(check)?;
        }
    }
    if reference.is_null() {
        return Ok(());
    }
    // Legacy adapters can translate names and assemble content before Rust sees their output.
    let diff: DiffRef = serde_json::from_value(reference.clone())
        .map_err(|_| parameter("lab prompts require a registered diff_ref"))?;
    let entry = repos
        .get(&diff.repo_id)
        .ok_or_else(|| parameter("unknown lab diff repository"))?;
    guard_diff(lab, entry, &diff)
}

/// Reject denied paths in the resolved diff before any bytes are sent to a review leg.
pub(crate) fn guard_diff(lab: &Lab, entry: &RepoEntry, diff: &DiffRef) -> Result<(), ToolError> {
    for name in crate::prompt_git::list_changed_files(entry, diff)
        .map_err(|_| parameter("lab prompt could not verify changed file paths"))?
    {
        if lab.denies(Path::new(&name)) {
            return Err(parameter("lab prompt refused a denied data path"));
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "lab_tests.rs"]
mod tests;
