use crate::runs::Runs;
use pg_worker_core::{
    executable_test_support::write_executable,
    run::{
        group::Confinement,
        supervise::Config,
        supervisor::{Supervisor, SupervisorCfg},
    },
};
use serde_json::{json, Value};
use std::{path::Path, process::Command, sync::Arc};

#[path = "../tests/common/named_host_policy.rs"]
mod policy;

#[test]
fn named_host_policy_at_spawn_admission() {
    // Use the real MCP dispatcher without binding a socket. Isolate the fixture policy
    // and adapter variables from tests that also exercise dispatch.
    const CHILD: &str = "PG_NAMED_HOST_SPAWN_TEST_STATE";
    if let Some(state) = std::env::var_os(CHILD) {
        check_admission(Path::new(&state));
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path();
    let route = state.join("route");
    let launch = state.join("launch");
    let plan =
        json!({"legs":[],"first_leg":{"id":"fixture","harness":"h","model":"m","family":"f"}});
    let spec =
        json!({"argv":["/bin/true"],"cwd":state,"env":{},"prompt":"fixture","stdin":"fixture"});
    write_executable(&route, format!("#!/bin/sh\nprintf '%s' '{plan}'\n"));
    write_executable(
        &launch,
        format!("#!/bin/sh\ncat >/dev/null\nprintf '%s' '{spec}'\n"),
    );
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "named_host_spawn_tests::named_host_policy_at_spawn_admission",
            "--nocapture",
        ])
        .env_clear()
        .env("HOME", state)
        .env("PATH", "/usr/bin:/bin")
        .env(CHILD, state)
        .env("FLEET_HOST_POLICY", state.join("host-policy.json"))
        .env("PG_SPAWND_ADAPTER", route)
        .env("PG_SPAWND_LAUNCH_CMD", launch)
        .current_dir(state)
        .output()
        .unwrap();
    assert!(
        output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn check_admission(state: &Path) {
    let runs = Runs::new(Arc::new(
        Supervisor::new(SupervisorCfg::new(Config {
            state_dir: state.to_owned(),
            confinement: Confinement::Plain,
            ..Config::default()
        }))
        .unwrap(),
    ));
    let call = |arguments| {
        let request =
            serde_json::from_value(json!({"name":"plangraph_agent_spawn","arguments":arguments}))
                .unwrap();
        crate::tools::dispatch(&request, state, "fixture-host", Some(&runs))
    };
    for (policy, accepted) in policy::host_policy_cases() {
        std::fs::write(state.join("host-policy.json"), policy.to_string()).unwrap();
        let reply =
            call(json!({"prompt":"fixture","card":{"x":1},"host":"fixture-host","dry_run":true}));
        if accepted {
            let value: Value =
                serde_json::from_str(reply.unwrap().content[0].as_text().unwrap().text.as_str())
                    .unwrap();
            assert_eq!(value["status"], "dry_run", "{policy}");
        } else {
            let error = reply.unwrap_err();
            assert!(
                error.message.contains("placement is on") && error.message.contains("fixture-host"),
                "{policy}: {error:?}"
            );
        }
    }
    std::fs::write(
        state.join("host-policy.json"),
        r#"{"hosts":[{"name":"fixture-host"}]}"#,
    )
    .unwrap();
    assert!(call(json!({"prompt":"fixture","card":{"x":1},"dry_run":true})).is_ok());
    for host in [json!(false), json!(42), json!([]), json!("  ")] {
        let error = call(json!({"prompt":"fixture","card":{"x":1},"host":host,"dry_run":true}))
            .unwrap_err();
        assert!(error.message.contains("nonempty string"), "{error:?}");
    }
    let error = call(
        json!({"prompt":"fixture","card":{"run_kind":"native-codex","repo":state},
                            "host":"fixture-host"}),
    )
    .unwrap_err();
    assert!(error.message.contains("placement is on"), "{error:?}");
    std::fs::write(state.join("host-policy.json"), "{").unwrap();
    let error =
        call(json!({"prompt":"fixture","card":{"x":1},"host":"fixture-host","dry_run":true}))
            .unwrap_err();
    assert!(error.message.contains("host policy"), "{error:?}");
    assert!(call(json!({"prompt":"fixture","card":{"x":1},"dry_run":true})).is_ok());
}
