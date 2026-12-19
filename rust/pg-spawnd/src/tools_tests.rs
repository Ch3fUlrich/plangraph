use super::*;

#[test]
fn native_steer_mcp_queues_for_a_running_run_by_run_id() {
    let state = tempfile::tempdir().unwrap();
    let run = state.path().join("runs/run-fixture");
    std::fs::create_dir_all(&run).unwrap();
    std::fs::write(
        run.join("record.json"),
        r#"{"run_id":"run-fixture","run_kind":"native-codex","status":"running","host":"fixture"}"#,
    )
    .unwrap();
    let request = serde_json::from_value(serde_json::json!({
        "name":"plangraph_agent_steer",
        "arguments":{"run_id":"run-fixture","message":"remove the sample item"}
    }))
    .unwrap();
    assert!(dispatch(&request, state.path(), "fixture", None).is_ok());
    assert!(std::fs::read_to_string(run.join("steer.json"))
        .unwrap()
        .contains("remove the sample item"));
}

#[test]
fn job_tools_require_registry() {
    for verb in ["cancel", "steer", "status"] {
        let request: CallToolRequestParams = serde_json::from_value(serde_json::json!({
            "name":format!("plangraph_agent_{verb}"), "arguments":{}
        }))
        .unwrap();
        let error = dispatch(&request, std::path::Path::new("."), "local", None).unwrap_err();
        assert_eq!(error.message, "no run registry attached");
        assert_eq!(error.code, rmcp::model::ErrorCode::INTERNAL_ERROR);
    }
}

#[test]
fn python_float_coercion() {
    let large = serde_json::from_str("123456789012345678901234567890").unwrap();
    assert_eq!(python_str(&large), "1.2345678901234568e+29");
    for (value, expected) in [
        (1e30, "1e+30"),
        (1.5, "1.5"),
        (1e-5, "1e-05"),
        (0.0001, "0.0001"),
        (1e16, "1e+16"),
        (123.0, "123.0"),
        (-0.5, "-0.5"),
        (12345678901234567.0, "1.2345678901234568e+16"),
    ] {
        assert_eq!(python_str(&serde_json::json!(value)), expected);
    }
}

#[test]
fn python_string_coercion() {
    for (value, expected) in [
        (serde_json::json!(12), "12"),
        (serde_json::json!(true), "True"),
        (serde_json::json!(false), "False"),
        (serde_json::json!(null), "None"),
        (serde_json::json!("text"), "text"),
        (
            serde_json::json!(["text", null, true]),
            "['text', None, True]",
        ),
        (serde_json::json!({"a":false}), "{'a': False}"),
    ] {
        assert_eq!(python_str(&value), expected);
    }
}

fn request(name: &str) -> CallToolRequestParams {
    serde_json::from_value(serde_json::json!({ "name": name })).expect("request")
}

#[test]
fn lists_the_embedded_fixture() {
    let listed = list_tools().tools;
    let mut fixture: serde_json::Value = serde_json::from_str(TOOLS_JSON).expect("fixture");
    fixture.as_array_mut().unwrap().extend(
        serde_json::from_str::<Vec<serde_json::Value>>(PACKAGE_TOOLS_JSON).expect("package tools"),
    );
    let mut base = serde_json::to_value(&listed).expect("tools");
    for tool in base.as_array_mut().unwrap() {
        if tool["name"] == "plangraph_agent_route" {
            let verbose = tool["inputSchema"]["properties"]
                .as_object_mut()
                .unwrap()
                .remove("verbose")
                .expect("native route option");
            assert_eq!(verbose["type"], "boolean");
        }
        if matches!(
            tool["name"].as_str(),
            Some("plangraph_agent_route" | "plangraph_agent_spawn")
        ) {
            let leg = tool["inputSchema"]["properties"]
                .as_object_mut()
                .unwrap()
                .remove("leg")
                .unwrap();
            assert_eq!(leg["type"], "string");
            assert_eq!(leg["enum"], serde_json::json!(["agy-cli", "claude-cli"]));
            assert!(leg["description"].as_str().unwrap().contains("agy-cli"));
        }
    }
    for tool in fixture.as_array_mut().unwrap() {
        tool["inputSchema"]["properties"]
            .as_object_mut()
            .unwrap()
            .remove("leg");
    }
    // Probe keeps its existing array selector in both catalogues.
    for tool in base.as_array_mut().unwrap() {
        if tool["name"] == "plangraph_agent_probe" {
            tool["inputSchema"]["properties"]
                .as_object_mut()
                .unwrap()
                .remove("leg");
        }
    }
    assert_eq!(base, fixture);
    assert_eq!(listed.len(), 18);
}

#[test]
fn tool_names_are_cached() {
    assert!(std::ptr::eq(tool_names(), tool_names()));
    assert_eq!(tool_names().len(), tools().len());
}

#[test]
fn health_payload_shape() {
    let result = call_tool(
        &request("plangraph_agent_health"),
        std::path::Path::new("unused"),
    )
    .expect("health");
    assert_eq!(result.is_error, Some(false));
    let text = result.content[0].as_text().expect("text").text.clone();
    let payload: serde_json::Value = serde_json::from_str(&text).expect("payload");
    assert_eq!(payload["status"], "healthy");
    assert_eq!(payload["daemon"], "pg-spawnd");
    assert_eq!(
        payload["spawner_version"],
        format!("pg-spawnd {}", env!("CARGO_PKG_VERSION"))
    );
    assert_eq!(payload["placement"], "off");
    for key in [
        "runner_jobs_total",
        "active_jobs_count",
        "catalog_models_count",
    ] {
        assert_eq!(payload[key], 0, "{key}");
    }
    assert_eq!(payload["gateway_default_url"], "");
}

#[test]
fn not_implemented_is_tool_error_naming_r6a_3() {
    let result = call_tool(
        &request("plangraph_session_list"),
        std::path::Path::new("unused"),
    )
    .expect("tool error");
    assert_eq!(result.is_error, Some(true));
    let text = result.content[0].as_text().expect("text").text.clone();
    assert!(text.contains("not implemented in pg-spawnd yet (R9)"));
}

#[test]
fn unknown_tool_is_protocol_error_naming_no_internals() {
    let error = call_tool(&request("no_such_tool"), std::path::Path::new("unused"))
        .expect_err("unknown tool");
    assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
    assert_eq!(error.message, "unknown tool: no_such_tool");
}

/// A blocked package is visible from the MCP entry point.
#[test]
fn package_probe_reports_a_blocked_prompt() {
    let state = tempfile::tempdir().unwrap();
    let run = state.path().join("runs/run-fixture");
    std::fs::create_dir_all(&run).unwrap();
    std::fs::write(
        run.join("record.json"),
        r#"{"run_id":"run-fixture","role":"implement","status":"needs_input","host":"fixture"}"#,
    )
    .unwrap();
    let request = serde_json::from_value(serde_json::json!({
        "name":"plangraph_package_probe",
        "arguments":{"run":"run-fixture"}
    }))
    .unwrap();
    let result = dispatch(&request, state.path(), "fixture", None).unwrap();
    let reply = serde_json::to_value(result).unwrap();
    let payload: serde_json::Value =
        serde_json::from_str(reply["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(payload["runs"][0]["verdict"], "blocked-prompt");
}
