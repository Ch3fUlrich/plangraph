//! Protected GO approval binding for `land-train deploy-apply`.
//!
//! `verify_bound_go` ensures `--go-evidence FILE` passes `go_verify::verify`, proves the approved
//! train head landed at `--landed-head` with the verified tree, and carries a bound deploy plan
//! digest and target list matching the plan on disk. CLI flags alone cannot override this binding.
use super::deploy::DeployPlan;
use super::deploy_post::RunTarget;
use super::git;
use super::go_verify::{verify, Evidence, Pins};
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeployBinding {
    plan_sha256: String,
    targets: Vec<String>,
}

fn refuse(reason: impl std::fmt::Display) -> String {
    format!("deploy-apply: protected GO approval {reason}")
}

fn extract_binding(doc: &Value) -> Result<(String, Vec<String>), String> {
    if let Some(deploy) = doc.get("deploy") {
        let binding: DeployBinding = serde_json::from_value(deploy.clone())
            .map_err(|e| refuse(format!("has invalid deploy binding: {e}")))?;
        return Ok((binding.plan_sha256, binding.targets));
    }
    if doc.get("deploy_plan_sha256").is_some() || doc.get("deploy_targets").is_some() {
        let sha = doc
            .get("deploy_plan_sha256")
            .and_then(Value::as_str)
            .ok_or_else(|| refuse("is missing deploy_plan_sha256"))?
            .to_owned();
        let raw_targets = doc
            .get("deploy_targets")
            .and_then(Value::as_array)
            .ok_or_else(|| refuse("is missing deploy_targets"))?;
        let targets = raw_targets
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| refuse("has non-string entry in deploy_targets"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        return Ok((sha, targets));
    }
    Err(refuse("has no bound deploy plan or target list"))
}

fn verify_landed_head(repo: &Path, landed_head: &str, ev: &Evidence) -> Result<(), String> {
    let landed_tree = git::out(
        repo,
        &["rev-parse", "--verify", &format!("{landed_head}^{{tree}}")],
    )
    .map_err(|e| refuse(format!("cannot read landed head {landed_head}: {e}")))?;
    if landed_tree != ev.tree {
        return Err(refuse(format!(
            "tree {} differs from landed head {landed_head} tree {landed_tree}",
            ev.tree
        )));
    }
    if landed_head == ev.head {
        return Ok(());
    }
    let parents_raw = git::out(repo, &["show", "-s", "--format=%P", landed_head])
        .map_err(|e| refuse(format!("cannot inspect parents of {landed_head}: {e}")))?;
    let parents: Vec<&str> = parents_raw.split_whitespace().collect();
    if parents == [ev.observed.pr_base.as_str(), ev.head.as_str()] {
        return Ok(());
    }
    Err(refuse(format!(
        "head {} is not landed at {landed_head}",
        ev.head
    )))
}

/// Verify that protected GO evidence exists, passes `go_verify`, matches `landed_head`,
/// and binds the exact `plan` digest and `targets` list.
pub fn verify_bound_go(
    plan: &DeployPlan,
    targets: &[RunTarget],
    repo: &Path,
    landed_head: &str,
    flags: &BTreeMap<String, String>,
) -> Result<(), String> {
    let go_path = flags
        .get("go-evidence")
        .ok_or_else(|| refuse("requires --go-evidence FILE"))?;
    let raw = std::fs::read(go_path)
        .map_err(|e| refuse(format!("cannot read --go-evidence {go_path}: {e}")))?;
    let doc: Value = serde_json::from_slice(&raw)
        .map_err(|e| refuse(format!("in {go_path} is invalid JSON: {e}")))?;
    let ev: Evidence = serde_json::from_value(doc.clone())
        .map_err(|e| refuse(format!("in {go_path} is invalid evidence: {e}")))?;
    let pins = Pins::protected().map_err(refuse)?;
    let refusals = verify(&ev, &pins);
    if !refusals.is_empty() {
        let reasons: Vec<String> = refusals
            .iter()
            .map(|r| format!("{}: {}", r.code, r.detail))
            .collect();
        return Err(refuse(format!("refused: {}", reasons.join("; "))));
    }
    verify_landed_head(repo, landed_head, &ev)?;
    let (bound_sha, bound_targets) = extract_binding(&doc)?;
    let plan_sha = plan.sha256()?;
    if bound_sha != plan_sha {
        return Err(refuse(format!(
            "plan digest {bound_sha} differs from plan {plan_sha}"
        )));
    }
    let expected_targets: Vec<String> = targets
        .iter()
        .map(|t| format!("{}@{}", t.family, t.host))
        .collect();
    if bound_targets != expected_targets {
        return Err(refuse(format!(
            "target list {bound_targets:?} differs from plan {expected_targets:?}"
        )));
    }
    Ok(())
}
