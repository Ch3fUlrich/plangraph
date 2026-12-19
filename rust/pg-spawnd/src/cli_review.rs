//! Low-trust CLI review provenance (rule 3.26), bound to a checked repository head.
use crate::{
    errors::ToolError,
    launch::LaunchSpec,
    placement::{parameter, Args},
};
use pg_worker_core::run::record::{RunRecord, Status};
use serde_json::{json, Value};
use std::{path::Path, time::Duration};

#[path = "cli_review_binding.rs"]
mod binding;
pub(crate) use binding::{completed as binding_completed, Dispatch};
pub(crate) const SONNET_HIGH_MODEL: &str = "claude-sonnet-5-5-high";

pub(crate) fn kind(args: &Args) -> Option<&str> {
    args.get("leg")
        .and_then(Value::as_str)
        .filter(|s| ["agy-cli", "claude-cli"].contains(s))
}
/// Check whether the leg supports native CLI review and provenance.
pub(crate) fn eligible(leg: &Value) -> bool {
    crate::muse::is_muse(leg)
        || matches!(
            (leg["harness"].as_str(), leg["model"].as_str()),
            (
                Some("agy"),
                Some("gemini-4-hydrogen-high" | "gemini-4-neon-high")
            ) | (Some("agy" | "claude"), Some(SONNET_HIGH_MODEL))
        )
}
/// The refusal of `select` when the route has no leg of the selector's harness.
pub(crate) const NO_LEG: &str = "no admitted CLI review leg";
/// Keep the planner's admitted legs for the requested native review harness.
pub(crate) fn select(args: &Args, text: String) -> Result<String, ToolError> {
    let Some(kind) = kind(args) else {
        return Ok(text);
    };
    let mut plan: Value =
        serde_json::from_str(&text).map_err(|_| parameter("invalid review route"))?;
    let harness = if kind == "agy-cli" { "agy" } else { "claude" };
    let legs: Vec<_> = plan["legs"]
        .as_array()
        .ok_or_else(|| parameter("invalid review route"))?
        .iter()
        .filter(|l| eligible(l) && l["harness"] == harness)
        .cloned()
        .collect();
    plan["first_leg"] = legs.first().cloned().ok_or_else(|| parameter(NO_LEG))?;
    plan["legs"] = json!(legs);
    Ok(plan.to_string())
}
pub(crate) fn cwd(
    args: &Args,
    fallback: std::path::PathBuf,
) -> Result<std::path::PathBuf, ToolError> {
    let requested = args["card"]
        .get("cwd")
        .or_else(|| args["card"]["diff_ref"].get("repo"));
    let registered = args["card"]["diff_ref"]["repo_id"]
        .as_str()
        .and_then(|id| crate::prompt::repos().remove(id));
    let registered_root = registered.map(|repo| json!(repo.root));
    let requested = requested.or(registered_root.as_ref());
    let Some(requested) = requested else {
        return Ok(fallback);
    };
    let path = requested
        .as_str()
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute() && p.is_dir())
        .ok_or_else(|| parameter("CLI review cwd must be an existing absolute checkout"))?;
    Ok(path)
}

pub(crate) fn git(cwd: &Path, args: &[&str]) -> Result<String, ToolError> {
    let result = pg_worker_core::workspace_resolver::git_command(cwd)
        .args(args)
        .output()
        .map_err(|_| parameter("review repository unavailable"))?;
    if !result.status.success() {
        return Err(parameter("review repository unavailable"));
    }
    String::from_utf8(result.stdout)
        .map(|s| s.trim().into())
        .map_err(|_| parameter("invalid git output"))
}
fn clean_head(cwd: &Path) -> Result<String, ToolError> {
    if !git(cwd, &["status", "--porcelain", "--untracked-files=no"])?.is_empty() {
        return Err(parameter("CLI review requires a clean worktree"));
    }
    git(cwd, &["rev-parse", "HEAD"])
}
pub(crate) fn prepare(
    args: &Args,
    launch: &mut LaunchSpec,
    leg: &Value,
) -> Result<Option<Dispatch>, ToolError> {
    crate::review_test_evidence::require_sandbox(launch)?;
    let card = &args["card"];
    let reference = &card["diff_ref"];
    let pinned = reference["head_sha"]
        .as_str()
        .or_else(|| reference["head"].as_str())
        .filter(|head| pg_worker_core::lane_delete::valid_sha(head));
    let head = match pinned {
        Some(head) if crate::muse::is_muse(leg) => head.to_owned(),
        _ => clean_head(&launch.cwd)?,
    };
    let expected = [card.get("head_sha"), reference.get("head_sha")];
    if expected
        .into_iter()
        .flatten()
        .any(|v| v.as_str() != Some(head.as_str()))
    {
        return Err(parameter("CLI review head does not match worktree"));
    }
    use pg_worker_core::fast_check_stamp as stamp;
    let reference_head = reference
        .get("head")
        .map(|value| {
            value
                .as_str()
                .ok_or_else(|| parameter("invalid review head"))
        })
        .transpose()?;
    if let Some(lane) = reference_head.filter(|target| stamp::is_lane_target(target)) {
        stamp::fetch_lane_receipt(&launch.cwd, &head, lane).map_err(|err| {
            parameter(format!(
                "CLI review requires a green receipt for {lane}: {err}"
            ))
        })?;
    } else {
        if let Some(reference) = reference_head {
            let resolved = git(
                &launch.cwd,
                &[
                    "rev-parse",
                    "--verify",
                    "--end-of-options",
                    &format!("{reference}^{{commit}}"),
                ],
            )?;
            if resolved != head {
                return Err(parameter("CLI review diff head does not match worktree"));
            }
        }
        crate::pre_review::require_local_fast_checks(&launch.cwd, &head)?;
    }
    let old = launch
        .prompt
        .as_deref()
        .ok_or_else(|| parameter("missing review prompt"))?;
    pg_spawnd::batch_writer_brief::ensure_expanded(old).map_err(parameter)?;
    crate::pre_review::require_review_shell(launch, leg)?;
    let dispatch = Dispatch::new(&launch.cwd, head, reference)?;
    let access = if leg["harness"] == "agy" {
        launch.argv.extend([
            "--settings".into(),
            json!({"permissions":{"allow":[
                "read_file(*)", "list_dir(*)", "grep_search(*)", "find_by_name(*)"
            ]}})
            .to_string(),
        ]);
        "Inspect this disposable checkout using file tools and read-only commands; run only bounded tests. "
    } else if crate::muse::is_muse(leg) {
        "Inspect this disposable checkout using repository tools. "
    } else {
        ""
    };
    let prompt = dispatch.prompt(launch, leg, access, old)?;
    if launch.stdin.as_deref() == Some(old) {
        launch.stdin = Some(prompt.clone());
    } else {
        let mut event: Value = serde_json::from_str(launch.stdin.as_deref().unwrap_or(""))
            .map_err(|_| parameter("invalid CLI prompt transport"))?;
        if event["event"] != "user" || event["message"]["content"] != old {
            return Err(parameter("invalid CLI prompt transport"));
        }
        event["message"]["content"] = json!(prompt);
        launch.stdin = Some(event.to_string() + "\n");
    }
    launch.prompt = Some(prompt);
    Ok(Some(dispatch))
}

#[path = "cli_review_checkout.rs"]
mod checkout;
pub(crate) use checkout::{finish_checkout, isolate, pinned_clone, verify_completion};

pub(crate) fn read_log(record: &RunRecord) -> std::io::Result<String> {
    let path = record.path().with_file_name("live.log");
    if std::fs::metadata(&path)?.len() > 8 * 1024 * 1024 {
        return Err(std::io::Error::other("review log too large"));
    }
    std::fs::read_to_string(path)
}

/// Read a single consistent response-side model from the Claude event stream.
pub(crate) fn reported_claude_model(record: &RunRecord) -> Option<String> {
    let log = read_log(record).ok()?;
    let mut models = std::collections::BTreeSet::new();
    for frame in log
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
    {
        let reported = match (frame["type"].as_str(), frame["subtype"].as_str()) {
            (Some("assistant"), _) => frame["message"]["model"].as_str(),
            (Some("system"), Some("init")) => frame["model"].as_str(),
            _ => None,
        };
        if let Some(model) = reported.filter(|model| !model.trim().is_empty()) {
            models.insert(model.to_owned());
        }
    }
    if models.len() != 1 {
        return None;
    }
    models.pop_first()
}

fn quota_args(record: &RunRecord, leg: &Value, card: &Value) -> Option<Vec<String>> {
    // stderr remains useful when logging failed, was disabled, or rotated away.
    let log = read_log(record).unwrap_or_default();
    let mut errors = Vec::new();
    let mut reset = None;
    for frame in log
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
    {
        if frame["event"] == "result" && frame["result"]["status"] != "SUCCESS" {
            if let Some(error) = frame["result"]["error"].as_str() {
                errors.push(error.to_owned());
            }
        } else if frame["type"] == "result" && frame["is_error"] == true {
            if let Some(error) = frame["result"].as_str() {
                errors.push(error.to_owned());
            }
        } else if frame["type"] == "rate_limit_event" {
            use pg_worker_core::outcome::{
                markers::{scan, Input},
                Marker,
            };
            let line = frame.to_string();
            if scan(&Input {
                exit: 1,
                stdout: &line,
                stderr: "",
                headers: &[],
                response_date: None,
                ts: 0.0,
            })
            .is_some_and(|hit| matches!(hit.marker, Marker::Quota | Marker::RateLimit))
            {
                errors.push("Error: quota exceeded.".into());
                reset = frame["rate_limit_info"]["resetsAt"].as_f64();
            }
        }
    }
    if let Some(stderr) = record
        .get("stderr_tail")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        errors.push(stderr.to_owned());
    }
    if errors.is_empty() {
        return None;
    }
    let mut argv = vec![
        "quota-result".into(),
        "--model".into(),
        leg["model"].as_str()?.into(),
        "--harness".into(),
        leg["harness"].as_str()?.into(),
        "--error".into(),
        errors.join("\n").chars().take(8192).collect(),
    ];
    for field in ["account", "combo"] {
        if let Some(value) = card[field].as_str() {
            argv.push(format!("--{field}={value}"));
        }
    }
    if let Some(reset) = reset {
        argv.extend(["--reset-at".into(), reset.to_string()]);
    }
    Some(argv)
}

/// Bind a completed CLI review to its checked repository and reported result.
pub(crate) fn finish(record: &mut RunRecord, status: Status, leg: &Value, card: &Value) {
    if record.get("role").and_then(Value::as_str) != Some("review")
        || !eligible(leg)
        || status == Status::DryRun
    {
        return;
    }
    let value = record.to_value();
    let binding = &value["review_binding"];
    let Some(state) = record
        .path()
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .map(Path::to_owned)
    else {
        return;
    };
    let text = crate::review_artifacts::review_text(&state, &value).unwrap_or_default();
    let unavailable = leg["harness"] == "agy" && text.starts_with("Agy review unavailable:");
    if unavailable {
        record.set("verdict", json!("fail"));
        record.set("findings", json!(text));
        if record.get("reason").is_none_or(Value::is_null) {
            record.set("reason", json!("agy_review_no_output"));
        }
    }
    // Book provider errors through the existing store/parser, never answer prose.
    if unavailable
        || status != Status::Completed
        || text.is_empty()
        || text.contains("VERDICT: HALT")
    {
        if let Some(argv) = quota_args(record, leg, card) {
            if !matches!(
                crate::adapter::Adapter(&state).run(&argv, Duration::from_secs(10)),
                Ok((0, _, _))
            ) {
                record.set("quota_record_error", json!(true));
            }
        }
        return;
    }
    let Some(head) = value["head_sha"].as_str() else {
        return;
    };
    let Some(cwd) = value["cwd"].as_str() else {
        return;
    };
    let checkout = value["review_checkout"].as_str().map(Path::new);
    let cwd = if crate::muse::is_muse(leg) {
        checkout.unwrap_or(Path::new(cwd))
    } else {
        Path::new(cwd)
    };
    if let Err(error) = checkout::verify_completion(cwd, checkout, head, binding) {
        record.set("review_binding_error", json!(error));
        record.set("reason", json!("review_checkout_verification_failed"));
        record.set("exit_code", json!(1));
        let _ = record.transition(Status::Failed, pg_worker_core::run::finalize::now());
        return;
    }
    let reported_model = if leg["harness"] == "claude" {
        let Some(model) =
            reported_claude_model(record).filter(|model| model.starts_with("claude-sonnet-5-5"))
        else {
            return;
        };
        Some(model)
    } else {
        None
    };
    let verdicts: Vec<_> = text
        .lines()
        .filter_map(|l| l.strip_prefix("VERDICT: "))
        .collect();
    let verdict = match verdicts.as_slice() {
        ["PASS"] => "pass",
        ["FAIL"] => "fail",
        ["ACCEPT"] if crate::muse::is_muse(leg) => "pass",
        ["REQUEST_CHANGES"] if crate::muse::is_muse(leg) => "fail",
        _ => return,
    };
    let paths = crate::review_citation::diff_paths(cwd, value["review_base"].as_str(), head);
    if verdict == "pass" && !crate::review_test_evidence::sufficient(&text, leg, &paths) {
        record.set("stdout_tail", json!(text));
        record.set("verdict", json!("no_verdict"));
        record.set("review_status", json!("no_verdict"));
        record.set("reason", json!("review_tests_unavailable"));
        return;
    }
    if verdict == "pass" && !crate::review_citation::names_file(&text, &paths) {
        record.set("stdout_tail", json!(text));
        record.set("verdict", json!("no_verdict"));
        record.set("review_status", json!("no_verdict"));
        record.set("reason", json!("weak_verdict"));
        return;
    }
    let gaming: Vec<_> = text
        .lines()
        .filter_map(|l| l.strip_prefix("TEST_GAMING: "))
        .collect();
    record.set("request_side_model", leg["model"].clone());
    if let Some(model) = reported_model {
        record.set("served_model", json!(model));
        record.set("served_family", json!("anthropic"));
        record.set("witness_kind", json!("cli_reported"));
        record.set(
            "served_witness_reason",
            json!("CLI model report; no authenticated provider witness (rule 3.26)"),
        );
    } else if !crate::muse::is_muse(leg) {
        // The Agy result is review text, not an authenticated report of the model that served it.
        record.set("served_model", json!("unwitnessed"));
        record.set("served_family", json!("unwitnessed"));
        record.set("witness_kind", Value::Null);
        record.set(
            "served_witness_reason",
            json!("Agy CLI exposes no authenticated served-model telemetry"),
        );
    }
    record.set("stdout_tail", json!(text));
    record.set("verdict", json!(verdict));
    record.set(
        "findings",
        json!(text
            .lines()
            .take_while(|l| !l.starts_with("VERDICT:"))
            .collect::<Vec<_>>()
            .join("\n")),
    );
    record.set("test_gaming", json!(gaming.as_slice() != ["no"]));
    record.set("finish_reason", json!("stop"));
    let mut completion = json!({"head_sha":head,"finish_reason":"stop"});
    if !binding.is_null() {
        completion["review_binding"] = binding.clone();
    }
    record.set("completion", completion);
}
#[cfg(test)]
#[path = "cli_review_isolation_tests.rs"]
mod isolation_tests;
#[cfg(test)]
#[path = "cli_review_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "cli_review_weak_tests.rs"]
mod weak_tests;
