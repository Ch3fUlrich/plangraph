//! Dispatch a multi-family split review through the running review supervisor.
use serde_json::{json, Value};
use std::io::{Read, Write};

/// Read a scoped dispatch request on stdin and print the durable seat envelope.
pub(crate) fn run(out: &mut dyn Write, tool: &str) -> Result<(), String> {
    let mut input = Vec::new();
    std::io::stdin()
        .take(8 * 1024 * 1024)
        .read_to_end(&mut input)
        .map_err(|e| e.to_string())?;
    let args: serde_json::Map<String, Value> =
        serde_json::from_slice(&input).map_err(|e| e.to_string())?;
    let response = review_parts(args, tool)?;
    serde_json::to_writer(&mut *out, &response).map_err(|e| e.to_string())?;
    writeln!(out).map_err(|e| e.to_string())
}

/// Plan a split preview from pinned objects without acquiring a supervisor seat.
fn review_parts(args: serde_json::Map<String, Value>, tool: &str) -> Result<Value, String> {
    if tool == "plangraph_agent_spawn"
        && args.get("dry_run") == Some(&json!(true))
        && args
            .get("card")
            .is_none_or(|card| card["review_parts"] != false)
    {
        return crate::review_part_scope::preview(&args)
            .map_err(|error| error.into_error_data().message.into_owned());
    }
    dispatch(args, tool)
}

#[cfg(any(unix, windows))]
/// Keep an attached native writer's review wait within its phase budget.
fn dispatch(args: serde_json::Map<String, Value>, tool: &str) -> Result<Value, String> {
    let deadline = args
        .get("card")
        .and_then(|card| card["native_review_deadline_unix"].as_f64());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
        .map_err(|e| e.to_string())?;
    runtime.block_on(async {
        let Some(deadline) = deadline else {
            return request(args, tool).await;
        };
        let remaining = (deadline - pg_worker_core::run::finalize::now()).clamp(0.0, 86400.0);
        tokio::time::timeout(
            std::time::Duration::from_secs_f64(remaining),
            request(args, tool),
        )
        .await
        .map_err(|_| "review_deadline: split review family coverage still outstanding")?
    })
}

/// Submit the review request and wait for the matching supervisor response.
#[cfg(any(unix, windows))]
async fn request(args: serde_json::Map<String, Value>, tool: &str) -> Result<Value, String> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    #[cfg(unix)]
    let stream = {
        if std::env::var_os("XDG_RUNTIME_DIR").is_none_or(|value| value.is_empty()) {
            return Ok(json!({"supervisor_unavailable":true}));
        }
        let path = crate::transport_unix::resolve_socket_path(None).map_err(prelaunch)?;
        crate::transport_unix::connect_optional(&path)
            .await
            .map_err(prelaunch)?
    };
    #[cfg(windows)]
    let stream = match tokio::time::timeout(
        std::time::Duration::from_secs(10),
        crate::transport_windows::connect_optional(),
    )
    .await
    {
        Ok(result) => result.map_err(prelaunch)?,
        Err(_) if tool == "plangraph_agent_route" => None,
        Err(_) => return Err(prelaunch("review supervisor connection timed out")),
    };
    let Some(stream) = stream else {
        return Ok(json!({"supervisor_unavailable":true}));
    };
    let mut stream = BufReader::new(stream);
    let initialize = json!({"jsonrpc":"2.0","id":1,"method":"initialize",
            "params":{"protocolVersion":"2025-03-26","capabilities":{},
                "clientInfo":{"name":"plangraph-review","version":"1"}}});
    stream
        .write_all(format!("{initialize}\n").as_bytes())
        .await
        .map_err(prelaunch)?;
    let mut line = String::new();
    stream.read_line(&mut line).await.map_err(prelaunch)?;
    let initialized: Value = serde_json::from_str(&line).map_err(prelaunch)?;
    if initialized["id"] != 1 || initialized["result"].is_null() {
        return Err(prelaunch("review supervisor did not initialize"));
    }
    let notify = json!({"jsonrpc":"2.0","method":"notifications/initialized"});
    let call = json!({"jsonrpc":"2.0","id":2,"method":"tools/call",
            "params":{"name":tool,"arguments":args}});
    stream
        .write_all(format!("{notify}\n{call}\n").as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    loop {
        line.clear();
        if stream
            .read_line(&mut line)
            .await
            .map_err(|e| e.to_string())?
            == 0
        {
            return Err("review supervisor closed without a receipt".into());
        }
        let response: Value = serde_json::from_str(&line).map_err(|e| e.to_string())?;
        if response["id"] != 2 {
            continue;
        }
        if let Some(error) = response["error"]["message"].as_str() {
            use pg_worker_core::batch_steps::{
                ReviewRouteCause, ReviewRouteKind, ReviewRouteStage,
            };
            if let Ok(cause) = serde_json::from_value::<ReviewRouteCause>(
                response["error"]["data"]["review_route_cause"].clone(),
            ) {
                if response["error"]["code"] == -32602
                    && cause.kind == ReviewRouteKind::Policy
                    && cause.stage == ReviewRouteStage::SplitDispatch
                    && cause.reason == "required_review_family_unavailable"
                {
                    return Ok(json!({"status":"review_route_refusal","cause":cause}));
                }
            }
            return Err(error.to_owned());
        }
        let body = response["result"]["content"][0]["text"]
            .as_str()
            .ok_or("review supervisor returned no receipt")?;
        return serde_json::from_str(body).map_err(|e| e.to_string());
    }
}

/// Mark transport failures that provably precede submission of the tool call.
#[cfg(any(unix, windows))]
fn prelaunch(error: impl std::fmt::Display) -> String {
    format!("review prelaunch: {error}")
}

#[cfg(not(any(unix, windows)))]
fn dispatch(_args: serde_json::Map<String, Value>, _tool: &str) -> Result<Value, String> {
    Err("review dispatch requires a local review supervisor".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Run Git in a temporary review checkout and return its trimmed output.
    fn git(root: &std::path::Path, args: &[&str]) -> String {
        let output = pg_worker_core::git_test_support::command(root)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    /// Create a range with exactly the requested number of changed lines.
    fn fixture_range(lines: usize) -> (tempfile::TempDir, String, String) {
        let repo = tempfile::tempdir().unwrap();
        let root = repo.path();
        git(root, &["init", "-q"]);
        git(root, &["commit", "--allow-empty", "-qm", "base"]);
        let base = git(root, &["rev-parse", "HEAD"]);
        std::fs::write(root.join("evidence.txt"), "edit\n".repeat(lines)).unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-qm", "review"]);
        let head = git(root, &["rev-parse", "HEAD"]);
        (repo, base, head)
    }

    /// Dry-run planning uses the requested commits even when the checkout is at the base.
    #[test]
    fn review_parts_previews_a_head_outside_the_checkout() {
        let (repo, base, head) = fixture_range(401);
        let root = repo.path();
        git(root, &["checkout", "--detach", &base]);

        let args = json!({"dry_run":true,"prompt":"Check the boundary.",
            "card":{"diff_ref":{"repo":root,"base":base,"head":head}}});
        let preview =
            review_parts(args.as_object().unwrap().clone(), "plangraph_agent_spawn").unwrap();
        assert_eq!(preview["status"], "dry_run");
        assert_eq!(preview["manifest"]["head"], head);
        assert_eq!(preview["seats"], json!([]));
        let parts = preview["manifest"]["parts"].as_array().unwrap();
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0]["changed_lines"], 400);
        assert_eq!(parts[2]["name"], "integration");
    }

    /// Joint planning caps patch sizes before starting either family.
    #[test]
    fn routed_leg_changed_line_limit_splits_before_seating() {
        let (repo, base, head) = fixture_range(7);
        let args = json!({"prompt":"Check the boundary.",
            "card":{"diff_ref":{"repo":repo.path(),"base":base,"head":head}}});
        let legs = [json!({"id":"fixture","tool_mode":"tools",
            "review_limits":{"max_changed_lines":3,"wall_clock_seconds":5}})];
        let scopes = crate::review_part_scope::joint_plan(args.as_object().unwrap(), &legs)
            .unwrap_or_else(|error| panic!("{}", error.into_error_data().message));
        assert_eq!(scopes.limits.max_changed_lines, 3);
        let counts: Vec<_> = scopes
            .plan
            .manifest
            .parts
            .iter()
            .filter(|part| part.changed_lines > 0)
            .map(|part| part.changed_lines)
            .collect();
        assert_eq!(counts, [3, 3, 1]);
    }
}
