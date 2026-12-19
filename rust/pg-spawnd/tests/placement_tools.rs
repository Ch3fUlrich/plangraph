#![cfg(unix)]
#[path = "common/binary.rs"]
mod binary;
mod common;
use common::{ChildGuard, McpClient, TempDir};
use serde_json::{json, Value};
struct Fixture {
    state: TempDir,
    _guard: ChildGuard,
    client: McpClient,
}
impl Fixture {
    fn new(output: &str, code: i32, stderr: &str) -> Self {
        Self::with_host(output, code, stderr, "local")
    }
    fn with_host(output: &str, code: i32, stderr: &str, host: &str) -> Self {
        let state = TempDir::new();
        let script = state.path().join("adapter");
        pg_worker_core::executable_test_support::write_executable(&script, format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'/argv\nprintf '%s' '{}'\nprintf '%s\\n' '{}' >&2\nexit {}\n",state.path().display(),output,stderr,code));
        let launch = state.path().join("launch");
        pg_worker_core::executable_test_support::write_executable(&launch, format!("#!/bin/sh\ncat >/dev/null\nprintf '%s' '{{\"argv\":[\"/bin/true\"],\"cwd\":\"{}\",\"env\":{{}},\"prompt\":\"fixture prompt\",\"stdin\":\"fixture prompt\"}}'\n", std::env::current_dir().unwrap().display()));
        let socket = state.path().join("socket");
        let child = std::process::Command::new(binary::spawnd())
            .arg("serve")
            .arg("--no-scope")
            .arg("--socket")
            .arg(&socket)
            .arg("--state")
            .arg(state.path())
            .env("PLANGRAPH_HOST", host)
            .env("XDG_CONFIG_HOME", state.path().join("config"))
            .env("PG_SPAWND_ADAPTER", script)
            .env("PG_SPAWND_LAUNCH_CMD", launch)
            .spawn()
            .unwrap();
        let guard = ChildGuard { child };
        let mut client = McpClient::connect(&socket);
        client.initialize();
        Self {
            state,
            _guard: guard,
            client,
        }
    }
    fn call(&mut self, verb: &str, args: Value) -> Value {
        self.client.request(
            "tools/call",
            json!({"name":format!("plangraph_agent_{verb}"),"arguments":args}),
        )
    }
}
#[test]
fn unknown_writer_names_survive_the_real_route_adapter() {
    let state = TempDir::new();
    let socket = state.path().join("socket");
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let child = std::process::Command::new(env!("CARGO_BIN_EXE_pg-spawnd"))
        .args(["serve", "--no-scope", "--socket"])
        .arg(&socket)
        .arg("--state")
        .arg(state.path())
        .env_remove("PG_SPAWND_ADAPTER")
        .env("PG_SPAWND_PYTHON", "python3")
        .env("PYTHONPATH", root.join("src"))
        .spawn()
        .unwrap();
    let _guard = ChildGuard { child };
    let mut client = McpClient::connect(&socket);
    client.initialize();
    let reply = client.request(
        "tools/call",
        json!({"name":"plangraph_agent_route", "arguments":{
            "card":{"estimate_tokens":1000}, "role":"review", "writer_families":["author"]
        }}),
    );
    assert_eq!(reply["error"]["code"], -32000, "{reply}");
    let message = reply["error"]["message"].as_str().unwrap();
    for name in ["accepted names:", "codex", "gpt", "deepseek", "anthropic"] {
        assert!(message.contains(name), "{message}");
    }
    assert!(message.chars().count() <= 300);
}
#[test]
fn research_route_and_spawn_record_an_attempt() {
    let leg = json!({"id":"sol","harness":"codex","model":"m","family":"gpt",
                     "max_request_tokens":900000});
    let plan = json!({"legs":[leg],"first_leg":leg});
    let mut f = Fixture::new(&plan.to_string(), 0, "");
    let args = json!({"prompt":"p","role":"research","card":{"estimate_tokens":400000},
                      "wait_seconds":2});
    let routed = f.call("route", args.clone());
    assert!(routed.get("error").is_none(), "{routed}");
    let argv = std::fs::read_to_string(f.state.path().join("argv")).unwrap();
    assert!(argv.contains("--role\nresearch\n"), "{argv}");

    let reply = f.call("spawn", args);
    assert!(reply.get("error").is_none(), "{reply}");
    let rows = records(&f);
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row["role"], "research");
    assert_eq!(row["status"], "completed");
    assert_eq!(row["attempts"].as_array().unwrap().len(), 1);
    assert_eq!(row["attempts"][0]["leg"], leg);
}

#[test]
fn research_route_refusal_lists_every_leg() {
    let details =
        "no eligible leg for 1m\nskip sol: limited\nskip hydrogen: web_access_unavailable";
    let refusal = json!({"error":details});
    let mut f = Fixture::new(
        &refusal.to_string(),
        2,
        "skip hydrogen: web_access_unavailable",
    );
    let reply = f.call(
        "route",
        json!({"role":"research","card":{"estimate_tokens":400000}}),
    );
    assert_eq!(reply["error"]["code"], -32000, "{reply}");
    assert_eq!(reply["error"]["message"], details);
}
#[test]
fn work_mode_settings_round_trip_refuses_invalid_and_resolves_auto() {
    let mut f = Fixture::new(r#"{"legs":[],"work_mode_writer_legs":[]}"#, 0, "");
    let repo = f.state.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let call = |f: &mut Fixture, mut args: Value| {
        args["repo"] = json!(repo);
        let r = f.client.request(
            "tools/call",
            json!({
                "name":"plangraph_work_mode", "arguments":args
            }),
        );
        assert!(r.get("error").is_none(), "{r}");
        serde_json::from_str::<Value>(r["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
    };
    assert_eq!(call(&mut f, json!({}))["work_mode"], "batch");
    let path = f.state.path().join("config/plangraph/work-mode.json");
    assert!(!path.exists(), "reads must not create config");
    for mode in ["piecewise", "batch", "auto"] {
        let row = call(&mut f, json!({"work_mode":mode}));
        assert_eq!(row["work_mode"], mode);
        assert_eq!(call(&mut f, json!({}))["work_mode"], mode);
        let saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved, json!({"work_mode":mode}));
        if mode == "auto" {
            assert_eq!(row["resolved_work_mode"], "piecewise");
            assert_eq!(row["work_mode_reason"], "auto: no writer legs served");
            let argv = std::fs::read_to_string(f.state.path().join("argv")).unwrap();
            assert!(argv.contains("--writer-snapshot"));
            assert!(argv.contains(r#""estimate_tokens":1"#));
        }
    }
    let before = std::fs::read(&path).unwrap();
    for value in [json!("future"), json!(null), json!(3), json!({"auto":null})] {
        let r = f.client.request(
            "tools/call",
            json!({
                "name":"plangraph_work_mode", "arguments":{"repo":repo,"work_mode":value}
            }),
        );
        assert!(r.get("error").is_some(), "{r}");
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
    std::fs::create_dir(repo.join(".plangraph")).unwrap();
    std::fs::write(
        repo.join(".plangraph/work-mode.json"),
        r#"{"work_mode":"batch"}"#,
    )
    .unwrap();
    let row = call(&mut f, json!({"work_mode":"piecewise"}));
    assert_eq!(row["work_mode"], "piecewise");
    assert_eq!(row["effective_work_mode"], "batch");
    assert_eq!(row["resolved_work_mode"], "batch");
}

#[test]
fn route_reports_resolved_work_mode_and_reason() {
    let mut f = Fixture::new(r#"{"legs":[],"work_mode_writer_legs":[]}"#, 0, "");
    let r = f.call("route", json!({"card":{}}));
    let row: Value =
        serde_json::from_str(r["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(row["work_mode"], "batch");
    assert_eq!(row["work_mode_reason"], "manual batch");
}

#[test]
fn printed_object_is_unchanged() {
    let printed = r#"{"b":1,"a":2,"f":1e-07}"#;
    for (verb, code) in [("route", 0), ("probe", 0), ("probe", 1)] {
        let mut f = Fixture::new(&format!(" \n{printed}\n "), code, "");
        let r = f.call(verb, json!({"card":{},"verbose":true}));
        if verb == "route" {
            let mut expected: Value = serde_json::from_str(printed).unwrap();
            expected["work_mode"] = json!("batch");
            expected["work_mode_reason"] = json!("manual batch");
            assert_eq!(
                serde_json::from_str::<Value>(r["result"]["content"][0]["text"].as_str().unwrap())
                    .unwrap(),
                expected
            );
        } else {
            assert_eq!(r["result"]["content"][0]["text"], printed);
        }
    }
}

#[test]
fn typed_options_precede_card_size() {
    let mut f = Fixture::new("{}", 0, "");
    for (key, value, message) in [
        (
            "role",
            json!("bad"),
            "role must be implement, review, orchestrate or research",
        ),
        (
            "writer_families",
            json!(1),
            "writer_families must be an array of strings",
        ),
        ("review_of", json!(1), "review_of must be a string"),
        ("require_bench", json!(1), "require_bench must be a bool"),
        ("bench_db", json!(1), "bench_db must be a string"),
    ] {
        let mut args = json!({"card":"x".repeat(24001)});
        args[key] = value;
        assert_eq!(f.call("route", args)["error"]["message"], message);
    }
}

#[test]
fn argv_and_passthrough() {
    let mut f = Fixture::new(r#"{"ok":false,"plan":1}"#, 0, "skip leg: reason");
    let r=f.call("route",json!({"card":{"x":1},"role":"review","writer_families":["a","b"],"review_of":"run-a","require_bench":true,"bench_db":"db","verbose":true}));
    assert_eq!(
        serde_json::from_str::<Value>(r["result"]["content"][0]["text"].as_str().unwrap()).unwrap(),
        json!({"ok":false,"plan":1,"work_mode":"batch","work_mode_reason":"manual batch"})
    );
    assert_eq!(std::fs::read_to_string(f.state.path().join("argv")).unwrap(),format!("--state\n{}\nroute\n--card\n{{\"x\":1}}\n--role\nreview\n--exclude-family\na\n--exclude-family\nb\n--review-of\nrun-a\n--require-bench\n--bench-db\ndb\n--json\n",f.state.path().display()));
    f.call(
        "probe",
        json!({"leg":["a","b"],"all_writers":true,"timeout":2}),
    );
    assert_eq!(
        std::fs::read_to_string(f.state.path().join("argv")).unwrap(),
        format!(
            "--state\n{}\nprobe\n--leg\na\n--leg\nb\n--all-writers\n--timeout\n2\n--json\n",
            f.state.path().display()
        )
    );
}
#[test]
fn exit_mapping() {
    for (verb, out, exit, code, kind) in [
        ("route", "{}", 2, -32000, "SpawnRefused"),
        ("route", "{}", 3, -32602, "BenchmarkError"),
        ("route", "{}", 1, -32602, "ValueError"),
        ("route", "{}", 7, -32603, "RuntimeError"),
        ("route", "bad", 0, -32603, "RuntimeError"),
        ("route", "[]", 0, -32603, "RuntimeError"),
        ("probe", "bad", 1, -32602, "ParameterRefused"),
    ] {
        let mut f = Fixture::new(out, exit, "reason");
        let r = f.call(verb, json!({"card":{}}));
        assert_eq!(r["error"]["code"], code, "{r}");
        assert_eq!(r["error"]["data"]["type"], kind, "{r}");
        if exit == 2 || exit == 3 || exit == 1 {
            assert_eq!(r["error"]["message"], "reason");
        }
        if exit == 3 {
            assert_eq!(r["error"]["data"]["exit_code"], 3);
        }
    }
    let mut f = Fixture::new(r#"{"ok":false}"#, 1, "");
    assert!(f.call("probe", json!({}))["result"].is_object());
}
#[test]
fn route_probe_validation() {
    let mut f = Fixture::new("{}", 0, "");
    for (verb, args, message) in [
        ("route", json!({}), "'card'"),
        (
            "route",
            json!({"card":{},"role":"bad"}),
            "role must be implement, review, orchestrate or research",
        ),
        (
            "route",
            json!({"card":{},"writer_families":1}),
            "writer_families must be an array of strings",
        ),
        (
            "route",
            json!({"card":{},"require_bench":1}),
            "require_bench must be a bool",
        ),
        (
            "route",
            json!({"card":{},"bench_db":1}),
            "bench_db must be a string",
        ),
        (
            "route",
            json!({"card":"x".repeat(24001)}),
            "card too large for the route adapter",
        ),
        (
            "probe",
            json!({"timeout":-1}),
            "timeout must be a number > 0",
        ),
    ] {
        let r = f.call(verb, args);
        assert_eq!(r["error"]["code"], -32602);
        assert_eq!(r["error"]["message"], message);
    }
}

fn records(f: &Fixture) -> Vec<Value> {
    std::fs::read_dir(f.state.path().join("runs"))
        .into_iter()
        .flatten()
        .map(|e| {
            serde_json::from_slice(&std::fs::read(e.unwrap().path().join("record.json")).unwrap())
                .unwrap()
        })
        .collect()
}
#[test]
fn spawn_validation_records() {
    let mut cases = vec![
        (json!({}), "'prompt'".to_string(), "KeyError", 1, "failed"),
        (
            json!({"prompt":"p"}),
            "spawn by card; card required".into(),
            "ParameterRefused",
            2,
            "refused",
        ),
    ];
    for (key, value, message) in [
        ("card", json!({}), "spawn by card; card required"),
        ("card", json!(null), "spawn by card; card required"),
        ("prompt", json!(1), "prompt must be a string"),
        ("card", json!([1]), "card must be an object"),
        (
            "role",
            json!("orchestrate"),
            "role must be implement, review or research",
        ),
        ("dry_run", json!(1), "dry_run must be a bool"),
        (
            "writer_families",
            json!(1),
            "writer_families must be an array of strings",
        ),
        ("require_bench", json!(1), "require_bench must be a bool"),
        ("bench_db", json!(1), "bench_db must be a string"),
        ("review_of", json!(1), "review_of must be a string"),
        (
            "wait_seconds",
            json!(-1),
            "wait_seconds must be a number >= 0",
        ),
    ] {
        let mut a = json!({"prompt":"p","card":{"x":1}});
        a[key] = value;
        cases.push((a, message.into(), "ParameterRefused", 2, "refused"));
    }
    for option in [
        "seats",
        "model_or_combo",
        "override_reason",
        "review_scope",
        "card.findings",
    ] {
        let mut a = json!({"prompt":"p","card":{"x":1},"role":"review"});
        if option == "seats" {
            a["seats"] = json!(true);
            a["role"] = json!("implement");
        } else if option == "card.findings" {
            a["card"]["findings"] = json!([1]);
            a["role"] = json!("implement");
        } else {
            a[option] = if option == "seats" {
                json!(true)
            } else {
                json!("value")
            };
        }
        cases.push((
            a,
            format!("{option} is not supported by pg-spawnd yet; use the Python spawner"),
            "ParameterRefused",
            2,
            "refused",
        ));
    }
    let mut f = Fixture::new("{}", 0, "");
    for (args, message, kind, exit, status) in cases {
        let before: Vec<_> = records(&f).iter().map(|r| r["run_id"].clone()).collect();
        let role = args.get("role").cloned().unwrap_or(json!("implement"));
        let r = f.call("spawn", args);
        assert_eq!(r["error"]["code"], -32602, "{r}");
        assert_eq!(r["error"]["message"], message);
        assert_eq!(r["error"]["data"]["type"], kind);
        let all: Vec<_> = records(&f)
            .into_iter()
            .filter(|r| !before.contains(&r["run_id"]))
            .collect();
        assert_eq!(all.len(), 1);
        let row = &all[0];
        keys(row, "attempts ended error events evidence exit_code host legs refusal role run_id served_family served_model served_witness_reason started status stderr_tail stdout_tail wait_cmd");
        assert_eq!(row["host"], "local");
        assert_eq!(row["error"], message);
        assert_eq!(row["status"], status);
        assert_eq!(row["exit_code"], exit);
        assert_eq!(row["refusal"], kind);
        assert_eq!(row["role"], role);
        assert!(row["ended"].is_number());
        assert_eq!(row["legs"], json!([]));
        assert_eq!(row["evidence"], json!([]));
    }
}
#[test]
fn dry_run_timestamp_round_trips_through_json() {
    let timestamp = 1793906523.3545647_f64;
    let record = json!({"started": timestamp, "ended": timestamp});
    let on_disk = serde_json::to_string_pretty(&record).unwrap();
    let read_back: Value = serde_json::from_str(&on_disk).unwrap();
    assert_eq!(read_back, record);
    assert_eq!(serde_json::to_string_pretty(&read_back).unwrap(), on_disk);
}

#[test]
fn a_claude_fallback_route_records_reason_codex_limited() {
    let leg = json!({"id":"claude-sonnet-5-5-high","harness":"claude","model":"claude-sonnet-5-5-high","family":"claude"});
    for (reasons, expected) in [
        (json!(["codex_limited"]), json!("codex_limited")),
        (json!([]), Value::Null),
    ] {
        let plan = json!({"legs":[leg.clone()],"first_leg":leg.clone(),"reasons":reasons});
        let mut f = Fixture::new(&plan.to_string(), 0, "");
        let args = json!({"prompt":"p","card":{"x":1},"dry_run":true,"writer_families":["writer"],"risk":"high","no_fallthrough":true,"verbose":true});
        let r = f.call("spawn", args);
        let text = r["result"]["content"][0]["text"].as_str().unwrap();
        let row: Value = serde_json::from_str(text).unwrap();
        assert_eq!(row["route_reason"], expected);
        let id = row["run_id"].as_str().unwrap();
        let file =
            std::fs::read_to_string(f.state.path().join("runs").join(id).join("record.json"));
        assert_eq!(text, file.unwrap());
    }
}

#[test]
fn spawn_dry_run_and_no_launch() {
    let plan = json!({"legs":[],"first_leg":{"id":"leg","harness":"h","model":"m","family":"f"}});
    let mut f = Fixture::new(&plan.to_string(), 0, "");
    let mut args = json!({"prompt":"p","card":{"x":1},"dry_run":true,"writer_families":["writer"],"review_of":"run-a","risk":"high","no_fallthrough":true,"verbose":true});
    let r = f.call("spawn", args.clone());
    let text = r["result"]["content"][0]["text"].as_str().unwrap();
    let row: Value = serde_json::from_str(text).unwrap();
    assert_eq!(records(&f), vec![row.clone()]);
    let id = row["run_id"].as_str().unwrap();
    let file = std::fs::read_to_string(f.state.path().join("runs").join(id).join("record.json"));
    assert_eq!(text, file.unwrap());
    keys(&row, "attempts card_hash chosen_leg cwd ended events exit_code host item_key job_id pid plan prompt_sha256 request_side_model role run_id served_family served_model served_witness_reason started status stderr_tail stdout_tail wait_cmd wake_variant witness_kind writer_family");
    keys(&row["attempts"][0], "leg provider_response request_side_model served_family served_model served_witness_reason skip_reason status stderr_tail stdout_tail witness_kind");
    keys(&row["plan"], "first_leg legs work_mode work_mode_reason");
    for leg in [
        &row["chosen_leg"],
        &row["plan"]["first_leg"],
        &row["attempts"][0]["leg"],
    ] {
        keys(leg, "family harness id model");
    }
    assert_eq!(row["status"], "dry_run");
    assert!(row["ended"].is_number());
    let mut expected_plan = plan.clone();
    expected_plan["work_mode"] = json!("batch");
    expected_plan["work_mode_reason"] = json!("manual batch");
    assert_eq!(row["plan"], expected_plan);
    assert_eq!(row["chosen_leg"], plan["first_leg"]);
    assert_eq!(row["role"], "implement");
    assert_eq!(row["exit_code"], 0);
    for key in ["request_side_model", "witness_kind"] {
        assert!(row[key].is_null());
    }
    for key in ["writer_family", "served_family"] {
        assert_eq!(row[key], "f");
    }
    assert_eq!(row["served_model"], "m");
    assert_eq!(
        row["cwd"],
        std::env::current_dir().unwrap().to_string_lossy().as_ref()
    );
    let tail = "[dry-run] Planned command: /bin/true [stdin: 14 bytes]";
    assert_eq!(row["stdout_tail"], tail);
    assert_eq!(
        row["attempts"],
        json!([{"leg":plan["first_leg"],"status":"dry_run","served_model":"m","served_family":"f","served_witness_reason":"no authenticated harness telemetry; skipped or unobserved leg","request_side_model":null,"witness_kind":null,"skip_reason":null,"provider_response":null,"stdout_tail":tail,"stderr_tail":""}])
    );
    use sha2::{Digest, Sha256};
    assert_eq!(
        row["card_hash"],
        format!("{:x}", Sha256::digest(b"{\"x\": 1}"))
    );
    let argv = std::fs::read_to_string(f.state.path().join("argv")).unwrap();
    assert!(argv.contains("--exclude-family\nwriter\n--review-of\nrun-a\n"));
    args["dry_run"] = json!(false);
    args["wait_seconds"] = json!(2);
    let r = f.call("spawn", args);
    assert!(r.get("error").is_none(), "{r}");
    let row: Value =
        serde_json::from_str(r["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(row["status"], "completed");
    assert_eq!(records(&f).len(), 2);
}
#[test]
fn adapter_failures_never_duplicate_records() {
    for (out, code, message) in [
        ("{}", 2, "reason"),
        ("{}", 3, "reason"),
        ("{}", 0, "route adapter returned no leg"),
    ] {
        let mut f = Fixture::new(out, code, "reason");
        let r = f.call("spawn", json!({"prompt":"p","card":{"x":1},"dry_run":true}));
        assert_eq!(r["error"]["message"], message);
        assert!(records(&f).is_empty());
    }
}

#[test]
fn valid_host_is_saved() {
    let mut f = Fixture::with_host("{}", 0, "", "test-host");
    f.call("spawn", json!({}));
    assert_eq!(records(&f)[0]["host"], "test-host");
}

fn keys(value: &Value, expected: &str) {
    let mut actual: Vec<_> = value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    actual.sort_unstable();
    assert_eq!(actual, expected.split_whitespace().collect::<Vec<_>>());
}
#[test]
fn findings_python_truthiness() {
    let plan = json!({"legs":[],"first_leg":{"id":"leg","harness":"h","model":"m","family":"f"}});
    let mut f = Fixture::new(&plan.to_string(), 0, "");
    for (findings, role, refused) in [
        (json!(false), "implement", false),
        (json!(0), "implement", false),
        (json!(0.0), "implement", false),
        (json!(""), "implement", false),
        (json!([]), "implement", false),
        (json!({}), "implement", false),
        (json!(null), "implement", false),
        (json!(["x"]), "implement", true),
        (json!(["x"]), "review", false),
    ] {
        let r = f.call(
            "spawn",
            json!({"prompt":"p","card":{"findings":findings},"role":role,"dry_run":true}),
        );
        assert_eq!(r.get("error").is_some(), refused, "{r}");
    }
}

#[test]
fn auto_route_uses_writer_snapshot_for_every_role_and_manual_bypasses_it() {
    for (served, score, unavailable, expected) in [
        (true, json!(50.0), Value::Null, "batch"),
        (false, json!(60.0), json!("limited"), "piecewise"),
        (true, json!(49.9), Value::Null, "piecewise"),
    ] {
        for role in ["implement", "review", "orchestrate"] {
            let plan = json!({"legs":[{"id":"review-only-strong"}], "work_mode_writer_legs":[{
                "id":"writer-decides", "aa_intelligence":score, "served":served, "unavailable_reason":unavailable
            }]});
            let mut f = Fixture::new(&plan.to_string(), 0, "");
            let config = f.state.path().join(".plangraph");
            std::fs::create_dir(&config).unwrap();
            for mode in ["auto", "piecewise", "batch"] {
                std::fs::write(
                    config.join("work-mode.json"),
                    json!({"work_mode":mode}).to_string(),
                )
                .unwrap();
                let reply = f.call("route", json!({"role":role, "writer_families":["openai"], "card":{"repo":f.state.path()}}));
                let row: Value =
                    serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap())
                        .unwrap();
                assert_eq!(
                    row["work_mode"],
                    if mode == "auto" { expected } else { mode }
                );
                let reason = row["work_mode_reason"].as_str().unwrap();
                assert!(
                    reason.contains(if mode == "auto" {
                        "writer-decides"
                    } else {
                        "manual"
                    }),
                    "{row}"
                );
                assert!(row.get("work_mode_writer_legs").is_none());
                let argv = std::fs::read_to_string(f.state.path().join("argv")).unwrap();
                assert_eq!(argv.contains("--writer-snapshot"), mode == "auto");
            }
        }
    }
}

#[test]
fn review_route_demotes_a_leg_with_four_missing_verdicts() {
    let plan = r#"{"legs":[{"id":"unreliable"},{"id":"healthy"}],"first_leg":{"id":"unreliable"}}"#;
    let mut fixture = Fixture::new(plan, 0, "");
    for attempt in 0..10 {
        let id = format!("run-review{attempt}");
        let dir = fixture.state.path().join("runs").join(&id);
        std::fs::create_dir_all(&dir).unwrap();
        let stdout = if attempt < 4 { "" } else { "VERDICT: PASS" };
        std::fs::write(
            dir.join("record.json"),
            json!({"run_id":id,"role":"review","status":"completed","ended":attempt + 1,
                "chosen_leg":{"id":"unreliable"},"stdout_tail":stdout})
            .to_string(),
        )
        .unwrap();
    }
    let route = fixture.call(
        "route",
        json!({"card":{},"role":"review","writer_families":["gpt"],"verbose":true}),
    );
    let route: Value =
        serde_json::from_str(route["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(route["first_leg"]["id"], "healthy");
    assert_eq!(route["legs"][1]["id"], "unreliable");
    assert_eq!(route["review_health_alerts"][0]["no_verdict"], 4);
}

#[path = "placement_tools_fixture/controller.rs"]
mod controller;
