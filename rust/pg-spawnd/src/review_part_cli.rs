//! Dispatch a multi-family split review through the running review supervisor.
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

/// Preview a review route or dispatch a scoped request through the supervisor.
pub(crate) fn run(out: &mut dyn Write, route_only: bool) -> Result<(), String> {
    let args = read_request()?;
    let response = if route_only {
        request("plangraph_agent_route", args)?
    } else {
        review_parts(args)?
    };
    serde_json::to_writer(&mut *out, &response).map_err(|e| e.to_string())?;
    writeln!(out).map_err(|e| e.to_string())
}

/// Extract just the metadata that an admitted review route may persist.
pub(crate) fn effort_decision(card: &Value) -> Option<&str> {
    card["effort"]
        .as_str()
        .filter(|effort| matches!(*effort, "high" | "xhigh" | "max"))?;
    card["effort_decision"].as_str().filter(|decision| {
        decision
            .strip_prefix("D-")
            .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
    })
}

/// Return elevated effort evidence, with a bounded diagnostic for compatibility launches.
pub(crate) fn effort_record(out: &mut dyn Write, compat: bool) -> Result<(), String> {
    let record = if compat {
        bounded_effort_record(read_request, Duration::from_secs(30))
    } else {
        project_effort(Value::Object(read_request()?)).unwrap_or_else(|| json!({}))
    };
    writeln!(out, "{record}").map_err(|error| error.to_string())
}

/// Keep the decision and requested effort together when both fields are valid.
fn project_effort(card: Value) -> Option<Value> {
    let decision = effort_decision(&card)?;
    Some(json!({"effort_decision":decision,"review_requested_effort":card["effort"]}))
}

/// Bound reading and projecting optional launch metadata, including an unfinished input pipe.
fn bounded_effort_record(
    read: impl FnOnce() -> Result<serde_json::Map<String, Value>, String> + Send + 'static,
    timeout: Duration,
) -> Value {
    let missing = |reason: &str| json!({"event":"review_effort_missing","reason":reason});
    let (reply, result) = mpsc::channel();
    let worker = std::thread::Builder::new().spawn(move || {
        let projection = read().map_err(|_| "invalid_request").and_then(|request| {
            project_effort(Value::Object(request)).ok_or("invalid_launch_metadata")
        });
        let _ = reply.send(projection);
    });
    if worker.is_err() {
        return missing("projection_start_failed");
    }
    match result.recv_timeout(timeout) {
        Ok(projection) => projection.unwrap_or_else(missing),
        Err(RecvTimeoutError::Timeout) => missing("projection_timeout"),
        Err(RecvTimeoutError::Disconnected) => missing("projection_failed"),
    }
}

/// Decode a bounded JSON request from the command's stdin.
fn read_request() -> Result<serde_json::Map<String, Value>, String> {
    let mut input = Vec::new();
    std::io::stdin()
        .take(8 * 1024 * 1024)
        .read_to_end(&mut input)
        .map_err(|e| e.to_string())?;
    serde_json::from_slice(&input).map_err(|e| e.to_string())
}

/// Preview objects locally or send a live request to the supervisor.
fn review_parts(args: serde_json::Map<String, Value>) -> Result<Value, String> {
    if args.get("dry_run") == Some(&json!(true))
        && args
            .get("card")
            .is_none_or(|card| card["review_parts"] != false)
    {
        crate::review_part_scope::preview(&args)
            .map_err(|error| error.into_error_data().message.into_owned())
    } else {
        request("plangraph_agent_spawn", args)
    }
}

#[cfg(unix)]
fn request(tool: &str, args: serde_json::Map<String, Value>) -> Result<Value, String> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
        .map_err(|e| e.to_string())?;
    runtime.block_on(async {
        let path = crate::transport_unix::resolve_socket_path(None)?;
        let stream = crate::transport_unix::connect(&path).await?;
        let mut stream = BufReader::new(stream);
        let initialize = json!({"jsonrpc":"2.0","id":1,"method":"initialize",
            "params":{"protocolVersion":"2025-03-26","capabilities":{},
                "clientInfo":{"name":"plangraph-review","version":"1"}}});
        stream
            .write_all(format!("{initialize}\n").as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        let mut line = String::new();
        stream
            .read_line(&mut line)
            .await
            .map_err(|e| e.to_string())?;
        let initialized: Value = serde_json::from_str(&line).map_err(|e| e.to_string())?;
        if initialized["id"] != 1 || initialized["result"].is_null() {
            return Err("review supervisor did not initialize".into());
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
                return Err(error.to_owned());
            }
            let body = response["result"]["content"][0]["text"]
                .as_str()
                .ok_or("review supervisor returned no receipt")?;
            return serde_json::from_str(body).map_err(|e| e.to_string());
        }
    })
}

#[cfg(not(unix))]
fn request(_tool: &str, _args: serde_json::Map<String, Value>) -> Result<Value, String> {
    Err("split review dispatch requires a Unix review supervisor".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stalled projection reports absent effort without waiting for its input.
    #[test]
    fn bounded_effort_projection_reports_timeout() {
        let (unblock, wait) = mpsc::channel();
        let event = bounded_effort_record(
            move || {
                wait.recv().unwrap();
                Ok(serde_json::Map::new())
            },
            Duration::from_millis(10),
        );
        unblock.send(()).unwrap();
        assert_eq!(
            event,
            json!({"event":"review_effort_missing","reason":"projection_timeout"})
        );
    }

    /// Dry-run planning uses the requested commits even when the checkout is at the base.
    #[test]
    fn review_parts_previews_a_head_outside_the_checkout() {
        let repo = tempfile::tempdir().unwrap();
        let root = repo.path();
        let git = |args: &[&str]| {
            let output = pg_worker_core::git_test_support::command(root)
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        git(&["init", "-q"]);
        git(&["commit", "--allow-empty", "-qm", "base"]);
        let base = git(&["rev-parse", "HEAD"]);
        std::fs::write(root.join("evidence.txt"), "edit\n".repeat(401)).unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "review"]);
        let head = git(&["rev-parse", "HEAD"]);
        git(&["checkout", "--detach", &base]);

        let args = json!({"dry_run":true,"prompt":"Check the boundary.",
            "card":{"diff_ref":{"repo":root,"base":base,"head":head}}});
        let preview = review_parts(args.as_object().unwrap().clone()).unwrap();
        assert_eq!(preview["status"], "dry_run");
        assert_eq!(preview["manifest"]["head"], head);
        assert_eq!(preview["seats"], json!([]));
        let parts = preview["manifest"]["parts"].as_array().unwrap();
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0]["changed_lines"], 400);
        assert_eq!(parts[2]["name"], "integration");
    }
}
