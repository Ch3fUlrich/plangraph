//! MCP tool catalogue and dispatch for `pg-spawnd`.
//!
//! `tools_list.json` contains the shared `TOOLS_METADATA` catalogue plus native
//! settings; Rust-only native review parameters are added below.

use rmcp::model::{
    CallToolRequestParams, CallToolResult, ContentBlock, ErrorCode, ListToolsResult, Tool,
};
use rmcp::ErrorData as McpError;
use std::collections::HashSet;
use std::sync::OnceLock;

/// Shared Python catalogue plus the Rust-only settings tool.
pub(crate) const TOOLS_JSON: &str = include_str!("tools_list.json");
const PACKAGE_TOOLS_JSON: &str = include_str!("package_probe_tools.json");

/// Advertise native tool options on top of the shared catalogue.
pub(crate) fn tools() -> Vec<Tool> {
    static TOOLS: OnceLock<Vec<Tool>> = OnceLock::new();
    TOOLS
        .get_or_init(|| {
            let mut catalogue: serde_json::Value =
                serde_json::from_str(TOOLS_JSON).expect("tool catalogue");
            for tool in catalogue.as_array_mut().expect("tool array") {
                if tool["name"] == "plangraph_agent_route" {
                    tool["inputSchema"]["properties"]["verbose"] = serde_json::json!({
                        "type":"boolean", "description":"Return the full route plan"
                    });
                }
                if matches!(
                    tool["name"].as_str(),
                    Some("plangraph_agent_route" | "plangraph_agent_spawn")
                ) {
                    tool["inputSchema"]["properties"]["leg"] = serde_json::json!({
                        "type":"string", "enum":["agy-cli", "claude-cli"],
                        "description":"Native review kind (role=review): agy-cli or claude-cli"
                    });
                }
            }
            let mut tools: Vec<Tool> =
                serde_json::from_value(catalogue).expect("valid native tool catalogue");
            tools.extend(
                serde_json::from_str::<Vec<Tool>>(PACKAGE_TOOLS_JSON)
                    .expect("valid package probe catalogue"),
            );
            tools
        })
        .clone()
}

fn tool_names() -> &'static HashSet<String> {
    static NAMES: OnceLock<HashSet<String>> = OnceLock::new();
    NAMES.get_or_init(|| {
        tools()
            .into_iter()
            .map(|tool| tool.name.into_owned())
            .collect()
    })
}

pub(crate) fn list_tools() -> ListToolsResult {
    ListToolsResult::with_all_items(tools())
}

fn health_json(total: u64, running: usize) -> String {
    format!(
        concat!(
            r#"{{"status":"healthy","daemon":"pg-spawnd","#,
            r#""spawner_version":"pg-spawnd {version}","placement":"off","#,
            r#""runner_jobs_total":{total},"active_jobs_count":{running},"#,
            r#""catalog_models_count":0,"gateway_default_url":""}}"#
        ),
        version = env!("CARGO_PKG_VERSION"),
        total = total,
        running = running
    )
}

/// Dispatch one `tools/call` request.
///
/// Unknown tool names are a JSON-RPC protocol error that reveals nothing about
/// the daemon internals; listed-but-unbuilt tools return an MCP tool error.
#[cfg(test)]
pub(crate) fn call_tool(
    request: &CallToolRequestParams,
    state: &std::path::Path,
) -> Result<CallToolResult, McpError> {
    call_tool_with_host(request, state, "local")
}

#[cfg(test)]
pub(crate) fn call_tool_with_host(
    request: &CallToolRequestParams,
    state: &std::path::Path,
    host: &str,
) -> Result<CallToolResult, McpError> {
    dispatch(request, state, host, None)
}
/// Dispatch MCP commands with the same owner reads as the installed CLI.
pub(crate) fn dispatch(
    request: &CallToolRequestParams,
    state: &std::path::Path,
    host: &str,
    runs: Option<&crate::runs::Runs>,
) -> Result<CallToolResult, McpError> {
    let name = request.name.as_ref();
    if matches!(name, "plangraph_package_probe" | "plangraph_package_wait") {
        let args = request.arguments.clone().unwrap_or_default();
        let payload =
            crate::package_probe::mcp(state, host, name == "plangraph_package_wait", &args)
                .map_err(crate::errors::ToolError::into_error_data)?;
        return Ok(CallToolResult::success(vec![ContentBlock::text(
            payload.to_string(),
        )]));
    }
    let verbose = request
        .arguments
        .as_ref()
        .and_then(|args| args.get("verbose"))
        == Some(&serde_json::Value::Bool(true));
    if name == "plangraph_work_mode" {
        let payload = crate::work_mode_settings::settings(
            state,
            &request.arguments.clone().unwrap_or_default(),
        )
        .map_err(crate::errors::ToolError::into_error_data)?;
        return Ok(CallToolResult::success(vec![ContentBlock::text(payload)]));
    }
    if name == "plangraph_agent_steer" {
        if let Some(args) = request
            .arguments
            .as_ref()
            .filter(|args| args.contains_key("run_id"))
        {
            let reply = crate::native_steer::mcp(state, args)
                .map_err(crate::errors::ToolError::into_error_data)?;
            return Ok(CallToolResult::success(vec![ContentBlock::text(
                reply.to_string(),
            )]));
        }
    }
    if matches!(
        name,
        "plangraph_agent_cancel" | "plangraph_agent_steer" | "plangraph_agent_status"
    ) && !(name == "plangraph_agent_status"
        && request
            .arguments
            .as_ref()
            .is_some_and(|a| a.contains_key("run_id")))
    {
        if let Some(runs) = runs {
            let payload = runs
                .job_tool(state, name, &request.arguments.clone().unwrap_or_default())
                .map_err(crate::errors::ToolError::into_error_data)?;
            if let Some(error) = crate::errors::refused_record_error(&payload) {
                return Err(error);
            }
            let text = if name == "plangraph_agent_steer" {
                serde_json::to_string_pretty(&payload).expect("JSON value")
            } else {
                crate::mcp_receipts::mcp_run_text(payload, state, verbose)
            };
            return Ok(CallToolResult::success(vec![ContentBlock::text(text)]));
        }
        return Err(
            crate::errors::ToolError::Internal("no run registry attached".into()).into_error_data(),
        );
    }
    if matches!(
        name,
        "plangraph_agent_route" | "plangraph_agent_probe" | "plangraph_agent_spawn"
    ) {
        let args = request.arguments.clone().unwrap_or_default();
        let payload = match name {
            "plangraph_agent_spawn" => {
                let runs = runs.ok_or_else(|| {
                    crate::errors::ToolError::Internal("supervisor unavailable".into())
                        .into_error_data()
                })?;
                let record = crate::spawn::spawn(state, &args, host, runs)
                    .map_err(crate::errors::ToolError::into_error_data)?;
                if let Some(error) = crate::errors::refused_record_error(&record) {
                    return Err(error);
                }
                Ok(crate::mcp_receipts::spawn_text(record, state, verbose))
            }
            "plangraph_agent_probe" => crate::placement::probe(state, &args),
            _ => crate::placement::route(state, &args)
                .and_then(|text| crate::mcp_receipts::route_text(text, &args)),
        }
        .map_err(crate::errors::ToolError::into_error_data)?;
        return Ok(CallToolResult::success(vec![ContentBlock::text(payload)]));
    }
    if matches!(
        name,
        "plangraph_agent_ps"
            | "plangraph_agent_result"
            | "plangraph_agent_status"
            | "plangraph_agent_steer"
    ) {
        let args = request.arguments.clone().unwrap_or_default();
        let required = |key: &str| {
            args.get(key)
                .ok_or_else(|| crate::errors::ToolError::Key(key.into()))
        };
        let payload = (|| {
            use serde_json::json;
            match name {
                "plangraph_agent_ps" => {
                    crate::records::reap::reap(state)?;
                    Ok(json!({"runs": crate::records_ps::list(state, false, false)}))
                }
                "plangraph_agent_result" | "plangraph_agent_status"
                    if args.contains_key("run_id") =>
                {
                    let id = required("run_id")?
                        .as_str()
                        .ok_or_else(|| crate::errors::ToolError::Value("unknown run id".into()))?;
                    if name == "plangraph_agent_status" {
                        if let Some(row) = crate::records::reap::dead_status(state, id) {
                            return Ok(row);
                        }
                    }
                    crate::run_owner_client::read(
                        state,
                        id,
                        false,
                        crate::run_owner_client::QUERY_BUDGET,
                    )
                }
                "plangraph_agent_result" => Err(crate::errors::ToolError::Key("run_id".into())),
                "plangraph_agent_status" => {
                    if let Some(id) = args.get("job_id") {
                        return Err(crate::errors::ToolError::Key(format!(
                            "Job {} not found",
                            python_str(id)
                        )));
                    }
                    Ok(json!({"jobs":[]}))
                }
                _ => {
                    let _job = python_str(required("job_id")?);
                    let _message = python_str(required("message")?);
                    Ok(json!({"ok":false,"steered":false,"error":"unknown job"}))
                }
            }
        })()
        .map_err(crate::errors::ToolError::into_error_data)?;
        if let Some(error) = crate::errors::refused_record_error(&payload) {
            return Err(error);
        }
        let text = if matches!(name, "plangraph_agent_status" | "plangraph_agent_result") {
            crate::mcp_receipts::mcp_run_text(payload, state, verbose)
        } else {
            serde_json::to_string_pretty(&payload)
                .map_err(|e| crate::errors::ToolError::Internal(e.to_string()).into_error_data())?
        };
        return Ok(CallToolResult::success(vec![ContentBlock::text(text)]));
    }
    match name {
        "plangraph_agent_health" => Ok(CallToolResult::success(vec![ContentBlock::text({
            let (total, running) = runs.map(|r| r.health_counts(state)).unwrap_or_default();
            health_json(total, running)
        })])),
        other if tool_names().contains(other) => {
            Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                "not implemented in pg-spawnd yet ({})",
                match other {
                    "plangraph_agent_query_catalog" => "R11",
                    _ => "R9",
                }
            ))]))
        }
        _ => Err(McpError::new(
            ErrorCode::INVALID_PARAMS,
            format!("unknown tool: {name}"),
            None,
        )),
    }
}

pub(crate) fn python_str(value: &serde_json::Value) -> String {
    // Known deviation: integer tokens beyond u64/i64 become f64, losing digits.
    // Keep this behavior rather than enabling workspace-wide arbitrary_precision.
    match value {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Null => "None".into(),
        serde_json::Value::Bool(true) => "True".into(),
        serde_json::Value::Bool(false) => "False".into(),
        serde_json::Value::Array(values) => format!(
            "[{}]",
            values
                .iter()
                .map(python_repr)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        serde_json::Value::Object(values) => format!(
            "{{{}}}",
            values
                .iter()
                .map(|(key, value)| format!(
                    "{}: {}",
                    python_repr(&serde_json::Value::String(key.clone())),
                    python_repr(value)
                ))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        serde_json::Value::Number(n) if n.is_f64() => python_float(n.as_f64().unwrap()),
        _ => value.to_string(),
    }
}

fn python_float(value: f64) -> String {
    // Rust's shortest round-trip formatter supplies the digits; Python chooses
    // scientific notation at different thresholds and pads signed exponents.
    let scientific = format!("{value:e}");
    let (mantissa, exponent) = scientific.split_once('e').unwrap();
    let exponent: i32 = exponent.parse().unwrap();
    if !(-4..16).contains(&exponent) {
        format!("{mantissa}e{exponent:+03}")
    } else {
        let mut decimal = value.to_string();
        if !decimal.contains('.') {
            decimal.push_str(".0");
        }
        decimal
    }
}

fn python_repr(value: &serde_json::Value) -> String {
    if let serde_json::Value::String(text) = value {
        let quote = if text.contains('\'') && !text.contains('"') {
            '"'
        } else {
            '\''
        };
        let escaped = text
            .replace('\\', "\\\\")
            .replace('\n', "\\n")
            .replace('\r', "\\r")
            .replace('\t', "\\t")
            .replace(quote, &format!("\\{quote}"));
        format!("{quote}{escaped}{quote}")
    } else {
        python_str(value)
    }
}

#[cfg(test)]
#[path = "tools_tests.rs"]
mod tests;
