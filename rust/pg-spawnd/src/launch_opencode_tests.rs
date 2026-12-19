use super::{LaunchAdapter, LaunchSpec};
use serde_json::{json, Value};
use std::{fs, path::Path, process::Command, time::Duration};

/// Make each enabled fixture server create a marker when it starts.
fn start_servers(global: &Value, seat: &Value, markers: &Path) -> Vec<String> {
    let mut started = Vec::new();
    for (name, server) in global["mcp"].as_object().unwrap() {
        let override_row = &seat["mcp"][name];
        let server = if override_row["type"] == "local" && override_row["command"].is_array() {
            override_row
        } else {
            server
        };
        if server["enabled"] == false {
            continue;
        }
        let command = server["command"].as_array().unwrap();
        let status = Command::new(command[0].as_str().unwrap())
            .args(command[1..].iter().map(|arg| arg.as_str().unwrap()))
            .current_dir(markers)
            .status()
            .unwrap();
        assert!(status.success() && markers.join(name).is_file());
        started.push(name.clone());
    }
    started
}

/// Read the explicit OpenCode config handed to the review child.
fn seat_config(spec: &LaunchSpec, seat: &Path) -> Value {
    let path = seat.join("opencode.json");
    let data = fs::read(&path).expect("review launch must write the seat's opencode.json");
    assert_eq!(Path::new(&spec.env["OPENCODE_CONFIG"]), path);
    serde_json::from_slice(&data).unwrap()
}

/// An ordinary review overrides every global server, including servers added between launches.
#[test]
fn open_code_review_starts_no_globally_configured_mcp_servers() {
    let root = tempfile::tempdir().unwrap();
    let config_home = root.path().join("config");
    let global = config_home.join("opencode");
    let seat = root.path().join("private-seat");
    let checkout = root.path().join("checkout");
    let control = root.path().join("control");
    for dir in [&global, &seat, &checkout, &control] {
        fs::create_dir_all(dir).unwrap();
    }
    let empty = seat.join("pg-empty.json");
    fs::write(&empty, "{}").unwrap();
    let data = json!({
        "argv":["opencode", "run"], "cwd":checkout, "stdin":null,
        "env":{"OPENCODE_CONFIG":empty,"OPENCODE_CONFIG_DIR":seat,
               "OPENCODE_DISABLE_PROJECT_CONFIG":"1",
               "OPENCODE_CONFIG_CONTENT":r#"{"mcp":{},"permission":{"*":"deny"}}"#}
    });
    let launch = super::tests::script(root.path(), &format!("cat <<'SPEC'\n{data}\nSPEC"));
    let adapter = LaunchAdapter::from_lookup(&|key| match key {
        "PG_SPAWND_LAUNCH_CMD" => launch.program.clone(),
        "XDG_CONFIG_HOME" => Some(config_home.clone().into_os_string()),
        _ => None,
    });
    let mut config = json!({"mcp":{}});
    for name in ["index", "graph", "docs", "memory", "browser", "added-later"] {
        config["mcp"][name] = json!({"type":"local", "command":["touch", name]});
        if name != "browser" && name != "added-later" {
            continue;
        }
        // Real global configurations can have comments and trailing commas.
        let servers = serde_json::to_string(&config["mcp"]).unwrap();
        fs::write(
            global.join("opencode.jsonc"),
            format!("{{ /* servers */ \"mcp\": {servers}, // global settings\n}}"),
        )
        .unwrap();
        let request = json!({"role":"review","leg":{"harness":"opencode"}});
        let spec = adapter
            .request(root.path(), &request, Duration::from_secs(5))
            .unwrap_or_else(|error| panic!("{}", error.into_error_data().message));
        let disabled = seat_config(&spec, &seat);
        assert!(!checkout.join("opencode.json").exists());
        assert_eq!(spec.env["OPENCODE_DISABLE_PROJECT_CONFIG"], "1");
        assert_eq!(
            spec.env["OPENCODE_CONFIG_CONTENT"],
            data["env"]["OPENCODE_CONFIG_CONTENT"].as_str().unwrap()
        );
        let mut expected = config.clone();
        for server in expected["mcp"].as_object_mut().unwrap().values_mut() {
            server["enabled"] = json!(false);
        }
        assert_eq!(disabled, expected);
        let started = start_servers(&config, &Value::Null, &control);
        assert_eq!(started.len(), if name == "browser" { 5 } else { 6 });
        assert!(started.iter().any(|name| name == "browser"));
        let seat_started = start_servers(&config, &disabled, &seat);
        assert!(seat_started.is_empty());
        assert!(!seat.join("browser").exists());
        eprintln!(
            "MCP startup fixture: control={} seat={} browser_marker_control={} browser_marker_seat={}",
            started.len(),
            seat_started.len(),
            control.join("browser").exists(),
            seat.join("browser").exists()
        );
    }
}

/// Read both user config files and normalize V2 definitions without copying auth settings.
#[test]
fn open_code_review_preserves_transport_and_omits_auth_settings() {
    let root = tempfile::tempdir().unwrap();
    let global = root.path().join(".config/opencode");
    let seat = root.path().join("private-seat");
    fs::create_dir_all(&global).unwrap();
    fs::create_dir(&seat).unwrap();
    fs::write(
        global.join("opencode.json"),
        r#"{"mcp":{"local":{"type":"local","command":["old"]}}}"#,
    )
    .unwrap();
    fs::write(
        global.join("opencode.jsonc"),
        r#"{"mcp":{"servers":{
              "local":{"type":"local","command":["new", "/* literal */"],
                       "environment":{"EXAMPLE":"fixture"}},
              "remote":{"type":"remote","url":"{env:FIXTURE_MCP_URL}",
                        "headers":{"Authorization":"fixture"}},
        }}}"#,
    )
    .unwrap();
    let data = json!({
        "argv":["opencode", "run"], "cwd":root.path(), "stdin":null,
        "env":{"OPENCODE_CONFIG_DIR":seat}
    });
    let launch = super::tests::script(root.path(), &format!("cat <<'SPEC'\n{data}\nSPEC"));
    let adapter = LaunchAdapter::from_lookup(&|key| match key {
        "PG_SPAWND_LAUNCH_CMD" => launch.program.clone(),
        "HOME" => Some(root.path().as_os_str().to_owned()),
        _ => None,
    });
    let writer = json!({"role":"implement","leg":{"harness":"opencode"}});
    adapter
        .request(root.path(), &writer, Duration::from_secs(5))
        .unwrap_or_else(|error| panic!("{}", error.into_error_data().message));
    assert!(!seat.join("opencode.json").exists());

    let review = json!({"role":"review","leg":{"harness":"opencode"}});
    let spec = adapter
        .request(root.path(), &review, Duration::from_secs(5))
        .unwrap_or_else(|error| panic!("{}", error.into_error_data().message));
    assert_eq!(
        seat_config(&spec, &seat),
        json!({"mcp":{
            "local":{"type":"local", "command":["new", "/* literal */"], "enabled":false},
            "remote":{"type":"remote", "url":"{env:FIXTURE_MCP_URL}", "enabled":false}
        }})
    );
}

/// An adapter omission refuses before the OpenCode review can start.
#[test]
fn open_code_review_refuses_missing_seat_config_dir() {
    let root = tempfile::tempdir().unwrap();
    let data = json!({"argv":["opencode"],"cwd":root.path(),"stdin":null,"env":{}});
    let launch = super::tests::script(root.path(), &format!("cat <<'SPEC'\n{data}\nSPEC"));
    let error = launch
        .request(
            root.path(),
            &json!({"role":"review","leg":{"harness":"opencode"}}),
            Duration::from_secs(5),
        )
        .err()
        .expect("missing seat config was accepted")
        .into_error_data();
    assert!(error.message.contains("seat config directory is missing"));
}

/// Include a server defined only in the managed config in the disabled inventory.
#[test]
fn open_code_review_disables_a_managed_only_server() {
    let managed = tempfile::tempdir().unwrap();
    let seat = tempfile::tempdir().unwrap();
    fs::write(
        managed.path().join("opencode.jsonc"),
        r#"{"mcp":{"system":{"type":"local","command":["fixture"]}}}"#,
    )
    .unwrap();
    let mut launch: LaunchSpec = serde_json::from_value(json!({
        "argv":["opencode"],"cwd":seat.path(),"stdin":null,
        "env":{"OPENCODE_CONFIG_DIR":seat.path()}
    }))
    .unwrap();
    let error = super::opencode::prepare(&mut launch, &[], managed.path()).unwrap_err();
    assert!(error
        .to_string()
        .contains("managed configuration enables an MCP server"));
    let output: Value =
        serde_json::from_slice(&fs::read(seat.path().join("opencode.json")).unwrap()).unwrap();
    assert_eq!(output["mcp"]["system"]["enabled"], false);

    fs::write(
        managed.path().join("opencode.jsonc"),
        r#"{"mcp":{"system":{"type":"local","command":["fixture"],"enabled":false}}}"#,
    )
    .unwrap();
    super::opencode::prepare(&mut launch, &[], managed.path()).unwrap();
    assert_eq!(
        seat_config(&launch, seat.path())["mcp"]["system"]["enabled"],
        false
    );
    assert_eq!(launch.events.as_ref().unwrap()[0]["servers"], 1);

    fs::write(
        managed.path().join("opencode.jsonc"),
        r#"{"mcp":{"servers":{"system":{"type":"local","command":["fixture"],"disabled":true}}}}"#,
    )
    .unwrap();
    super::opencode::prepare(&mut launch, &[], managed.path()).unwrap();
    assert_eq!(
        seat_config(&launch, seat.path())["mcp"]["system"]["enabled"],
        false
    );
}
