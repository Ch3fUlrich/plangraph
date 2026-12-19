use super::*;

/// Route shadowing applies the configured controller reserve to a sampled host.
#[test]
fn route_shadow_uses_the_registry_controller_reserve_and_remote_switch() {
    use std::{
        fs,
        time::{SystemTime, UNIX_EPOCH},
    };

    let leg = json!({"id":"fixture-leg","harness":"codex","model":"fixture","family":"gpt"});
    let plan = json!({"legs":[leg],"first_leg":leg});
    let mut fixture = Fixture::new(&plan.to_string(), 0, "");
    let config = fixture.state.path().join("config/plangraph");
    let shadow = fixture.state.path().join("placement-shadow");
    fs::create_dir_all(&config).unwrap();
    fs::create_dir_all(&shadow).unwrap();
    let host = |name, controller| {
        json!({
            "id":name, "aliases":[], "transport":"local", "os":"linux",
            "state_dir":"/fixture/state", "orchestration_only":controller,
            "writer_places":1,
            "session_mb":1, "roles":["implement"], "repos":{},
            "caps":{"max_runs":4,"max_writers":2,"max_seats":2,"max_sessions":2,"mem_floor_mb":512},
            "warmup":{"warmup_s":1,"ramp_mb":{"implement":512}}
        })
    };
    fs::write(
        config.join("hosts.json"),
        json!({"version":1,"self":"origin","hosts":[host("origin",true),host("closed",false)]})
            .to_string(),
    )
    .unwrap();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let sample = |name, available| {
        json!({
            "host":name, "ts":now, "reachable":true, "placement_open":true,
            "mem_total_mb":32768, "mem_available_mb":available, "mem_floor_mb":512,
            "cpus":16, "load1":0.5, "load5":0.5, "swap_used_mb":0,
            "swap_in_pages_per_s":0.0,"psi_cpu_avg10":0.0,"psi_mem_avg10":0.0,
            "work_free_bytes": 200_u64 << 30,"cargo_free_bytes":200_u64 << 30,
            "capabilities":{
                "checked_at":now,"sandbox_ok":true,"tools_ok":true,"tokens_ok":true,
                "trust_ok":true,"cargo_tools_ok":true,"keeper_ok":true,
                "run_root_ok":true,"target_dir_ok":true
            }
        })
    };
    fs::write(
        shadow.join("implement.json"),
        json!({"now":now,"class":"writer","demand":{"mem_mb":2048,"cores":1.0},
               "hosts":[sample("origin",5000),sample("closed",24000)]})
        .to_string(),
    )
    .unwrap();
    let response = fixture.call(
        "route",
        json!({"card":{"estimate_tokens":200},"role":"implement"}),
    );
    assert!(response.get("error").is_none(), "{response}");
    let log = fs::read_to_string(shadow.join("decisions.jsonl")).unwrap();
    let row: Value = serde_json::from_str(&log).unwrap();
    let decision = &row["decision"];
    assert_eq!(decision["host"], Value::Null, "{row}");
    let refusals = decision["refusals"].as_array().unwrap();
    assert!(
        refusals
            .iter()
            .any(|r| r["host"] == "origin"
                && r["reason"].as_str().unwrap().starts_with("mem 5000 MiB")),
        "{row}"
    );
    assert!(
        refusals
            .iter()
            .any(|r| r["host"] == "closed" && r["reason"] == "placement closed"),
        "{row}"
    );
}
