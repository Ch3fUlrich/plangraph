use serde_json::{json, Value};

#[cfg(unix)]
#[path = "../../test_support/python.rs"]
mod test_python;

/// Exercise the same stdin protocol used by the launch adapter.
fn select_overflow(request: Value) -> Value {
    placement_request("--overflow-json", request)
}

/// Invoke the placement boundary with the same input and output as the launch adapter.
fn placement_request(mode: &str, request: Value) -> Value {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let mut child = Command::new(env!("CARGO_BIN_EXE_pg-spawnd"))
        .args(["place", mode])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    write!(child.stdin.take().unwrap(), "{request}").unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "placement command refused input");
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn registered_checkout_compares_unnamed_builds_and_requested_hosts() {
    let compare = |role, explicit_cwd, explicit_host| {
        placement_request(
            "--overflow-compare",
            json!({
                "role": role, "explicit_cwd": explicit_cwd, "explicit_host": explicit_host
            }),
        )
    };
    assert_eq!(compare("implement", false, false), true);
    assert_eq!(compare("check", false, false), true);
    assert_eq!(compare("implement", true, false), false);
    assert_eq!(compare("implement", true, true), true);
    assert_eq!(compare("research", false, false), false);
}

#[test]
fn a_private_repository_keeps_its_local_admission_queue() {
    let mut request = json!({"compare_local":true,"public":false});
    let may_queue = |request| placement_request("--overflow-queue", request);
    assert_eq!(may_queue(request.clone()), true);
    request["public"] = json!(true);
    assert_eq!(may_queue(request.clone()), false);
    request["retry_native_disk"] = json!(true);
    assert_eq!(may_queue(request.clone()), true);
    request["sandbox_blocked"] = json!(true);
    assert_eq!(may_queue(request), false);
}

#[cfg(unix)]
#[test]
fn unavailable_placement_command_returns_a_refusal() {
    let scratch = tempfile::tempdir().unwrap();
    let home = scratch.path();
    let lookup = home.join("bin");
    std::fs::create_dir(&lookup).unwrap();
    let config = home.join("config/plangraph");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("hosts.json"),
        r#"{"self":"fixture","hosts":[]}"#,
    )
    .unwrap();
    pg_worker_core::executable_test_support::write_executable(
        lookup.join("pg-spawnd"),
        "#!/bin/sh\ncase \"$1:$2\" in place:--overflow-*) cat > \"$FIXTURE_DECIDE\"; exit \"$FIXTURE_PLACEMENT_EXIT\";; esac\nexec \"$FIXTURE_SPAWND\" \"$@\"\n",
    );
    let card = home.join("card.json");
    let prompt = home.join("prompt");
    std::fs::write(&card, r#"{"host":"requested-worker"}"#).unwrap();
    std::fs::write(&prompt, "fixture prompt").unwrap();
    for code in ["2", "127"] {
        let decide = home.join(format!("decide-{code}"));
        let output = placement_python(home, &lookup)
            .env("FIXTURE_PLACEMENT_EXIT", code)
            .env("FIXTURE_DECIDE", &decide)
            .args(["-m", "plangraph.spawner.overflow", "spawn", "--repo"])
            .arg(home.join("repo"))
            .arg("--card")
            .arg(&card)
            .arg("--prompt")
            .arg(&prompt)
            .arg("--state")
            .arg(home.join("runs"))
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        let record: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(record["status"], "refused");
        assert!(record["overflow_reason"]
            .as_str()
            .unwrap()
            .contains("placement unavailable"));
        let decision: Value = serde_json::from_slice(&std::fs::read(decide).unwrap()).unwrap();
        assert_eq!(decision["local_host"], "fixture", "{decision}");
        assert_eq!(decision["explicit_host"], "requested-worker", "{decision}");
    }
}

#[cfg(unix)]
#[test]
fn legacy_overflow_dispatches_an_admitted_local_fallback() {
    let scratch = tempfile::tempdir().unwrap();
    let home = scratch.path();
    let lookup = home.join("bin");
    let config = home.join("config/plangraph");
    let repo = home.join("repo");
    let mount = home.join("build-mount");
    std::fs::create_dir(&lookup).unwrap();
    std::fs::create_dir(&repo).unwrap();
    std::fs::create_dir(&mount).unwrap();
    std::fs::create_dir_all(&config).unwrap();
    let card = home.join("card.json");
    let prompt = home.join("prompt");
    std::fs::write(&card, r#"{"host":"requested-worker"}"#).unwrap();
    std::fs::write(&prompt, "fixture prompt").unwrap();
    for (public, floor) in [(false, 0_u64), (true, 0), (true, 1_000_000_000)] {
        std::fs::write(
            config.join("hosts.json"),
            json!({
                "self":"fixture",
                "public_repos":if public { vec!["plangraph"] } else { vec![] },
                "hosts":[{
                    "id":"fixture", "os":"linux", "transport":"local",
                    "roles":["implement"], "caps":{"mem_floor_mb":floor},
                    "warmup":{"ramp_mb":{"implement":1}},
                    "repos":{"plangraph":{"root":repo}}
                }]
            })
            .to_string(),
        )
        .unwrap();
        let output = pg_worker_core::host_command::capture(
            placement_python(home, &lookup)
                .env("PLANGRAPH_DISK_FLOOR_GB", "0")
                .env("PLANGRAPH_BUILD_MOUNTS", &mount)
                .env("PG_TEST_BUILD_MOUNT", &mount)
                .args(["-m", "plangraph.spawner.overflow", "spawn", "--repo"])
                .arg(&repo)
                .arg("--card")
                .arg(&card)
                .arg("--prompt")
                .arg(&prompt)
                .arg("--state")
                .arg(home.join("runs"))
                // Only the local spawn parser consumes this flag, before starting a run.
                .args(["--wait", "fixture-local-dispatch"]),
            std::time::Duration::from_secs(15),
        )
        .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert_eq!(
            stderr.contains("invalid float value: 'fixture-local-dispatch'"),
            floor == 0,
            "public={public} floor={floor}: {stderr}"
        );
        if floor != 0 {
            let record: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(record["status"], "refused");
        }
    }
}

/// Run the real Python entry point with a fixture transport isolated from live configuration.
#[cfg(unix)]
fn placement_python(home: &std::path::Path, lookup: &std::path::Path) -> std::process::Command {
    let spawnd = std::path::Path::new(env!("CARGO_BIN_EXE_pg-spawnd"));
    let mut python = test_python::command();
    python
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env(
            "PATH",
            std::env::join_paths([
                lookup,
                spawnd.parent().unwrap(),
                std::path::Path::new("/usr/bin"),
                std::path::Path::new("/bin"),
            ])
            .unwrap(),
        )
        .env("FIXTURE_SPAWND", spawnd)
        .env_remove("PG_JAIL_BIN")
        .env_remove("PLANGRAPH_BUILD_MOUNTS")
        .env_remove("PLANGRAPH_WORKTREE_MOUNTS")
        .env_remove("PLANGRAPH_ADMITTED_CARGO_TARGET")
        .env("PLANGRAPH_CARGO_TARGET_DIR", home.join("cargo"));
    python
}

#[cfg(unix)]
#[test]
fn unavailable_comparison_preserves_the_native_and_review_diff_policy() {
    use std::io::{Seek, Write};
    use std::time::{Duration, Instant};

    let scratch = tempfile::tempdir().unwrap();
    let home = scratch.path();
    let lookup = home.join("bin");
    let config = home.join("config/plangraph");
    std::fs::create_dir(&lookup).unwrap();
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("hosts.json"),
        json!({"self":"fixture","hosts":[{
            "id":"fixture", "os":"linux", "transport":"local",
            "roles":["implement","review"], "caps":{"mem_floor_mb":1_000_000_000u64},
            "warmup":{"ramp_mb":{"implement":1,"review":1}}
        }]})
        .to_string(),
    )
    .unwrap();
    pg_worker_core::executable_test_support::write_executable(
        lookup.join("pg-spawnd"),
        r#"#!/bin/sh
case "$1:$2" in
    place:--overflow-compare) echo attempted > "$FIXTURE_COMPARE"; exit 2 ;;
    place:--overflow-json) cat > "$FIXTURE_DECIDE"; echo '{"host":null,"reason":"fixture refusal"}'; exit 0 ;;
esac
exec "$FIXTURE_SPAWND" "$@"
"#,
    );
    let repo = home.join("repo");
    std::fs::create_dir(&repo).unwrap();
    for (role, with_diff, pinned) in [
        ("review", false, false),
        ("review", true, false),
        ("implement", false, false),
        ("implement", false, true),
    ] {
        let native = role == "implement";
        let compare = home.join(format!("compare-{role}-{with_diff}-{pinned}"));
        let decide = home.join(format!("decide-{role}-{with_diff}-{pinned}"));
        let mut card = json!({"repo": repo});
        if with_diff {
            card["diff_ref"] = json!({"repo":repo,"base":"a".repeat(40),"head":"b".repeat(40)});
        }
        if native {
            card["run_kind"] = json!("native-codex");
        }
        if pinned {
            card["host"] = json!("requested-worker");
        }
        let request = json!({"state":home.join("runs"),"role":role,"card":card,"prompt":"Check the fixture."});
        let mut input = tempfile::tempfile().unwrap();
        writeln!(input, "{request}").unwrap();
        input.rewind().unwrap();
        let mut command = placement_python(home, &lookup);
        command
            .env("PLANGRAPH_DISK_FLOOR_GB", "0")
            .env("PLANGRAPH_ADMISSION_WAIT_S", "0")
            .env("FIXTURE_COMPARE", &compare)
            .env("FIXTURE_DECIDE", &decide)
            .args(["-m", "plangraph.spawner.cli", "--supervise"])
            .stdin(input);
        let output = pg_worker_core::host_command::capture_with_stdin(
            &mut command,
            Instant::now() + Duration::from_secs(30),
        )
        .unwrap_or_else(|error| panic!("{role} diff={with_diff} pinned={pinned}: {error}"));
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(compare.is_file(), "comparison command was not attempted");
        let decision: Value = serde_json::from_slice(&std::fs::read(decide).unwrap()).unwrap();
        assert_eq!(decision["compare_local"], native || with_diff, "{decision}");
        assert_eq!(decision["local_host"], "fixture", "{decision}");
        assert_eq!(
            decision["explicit_host"],
            json!(pinned.then_some("requested-worker")),
            "{decision}"
        );
    }
}

/// Probe CPU load and pressure only when the host reports a positive core count.
#[cfg(unix)]
#[test]
fn host_readiness_keeps_cpu_probe_failures_separate_from_core_count() {
    let scratch = tempfile::tempdir().unwrap();
    let home = scratch.path();
    let lookup = home.join("bin");
    std::fs::create_dir(&lookup).unwrap();
    let config = home.join("config/plangraph");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("hosts.json"),
        json!({"self":"controller","hosts":[{
            "id":"fixture", "os":"linux", "transport":"ssh",
            "caps":{"mem_floor_mb":1}, "repos":{"plangraph":{"root":"/fixture/repo"}}
        }]})
        .to_string(),
    )
    .unwrap();
    pg_worker_core::executable_test_support::write_executable(
        lookup.join("ssh"),
        r#"#!/bin/sh
for last do :; done
case "$last" in
    *"pg-spawnd probe --json"*)
        : > "$FIXTURE_CPU_PROBE_ATTEMPT"
        case "$FIXTURE_CPU_PROBE" in
            success) printf '%s\n' '{"load1":2.5,"psi_cpu_avg10":1.5}' ;;
            empty) printf ' \n' ;;
            missing) printf '%s\n' '{"load1":2.5}' ;;
            failure) exit 3 ;;
        esac ;;
    *nproc*)
        test "$FIXTURE_CORE_COUNT" != failed || exit 3
        printf '%s\n' "$FIXTURE_CORE_COUNT" ;;
    *meminfo*) echo 'MemAvailable: 8000000 kB' ;;
    *"df -Pk"*) echo 'fixturefs 20000000 1 10000000 40% /' ;;
esac
"#,
    );
    for (core_response, probe, failure) in [
        ("0", "success", None),
        ("failed", "failure", None),
        ("10", "success", None),
        ("10", "empty", Some("missing_response")),
        ("10", "missing", Some("invalid_response")),
        ("10", "failure", Some("command_failed")),
    ] {
        let attempt = home.join(format!("cpu-{core_response}-{probe}"));
        let output = placement_python(home, &lookup)
            .env("FIXTURE_CPU_PROBE", probe)
            .env("FIXTURE_CPU_PROBE_ATTEMPT", &attempt)
            .env("FIXTURE_CORE_COUNT", core_response)
            .args([
                "-m",
                "plangraph.spawner.host_ready",
                "--host",
                "fixture",
                "--json",
            ])
            .output()
            .unwrap();
        let records: Value =
            serde_json::from_slice(&output.stdout).unwrap_or_else(|_| panic!("{output:?}"));
        let record = &records[0];
        let cores = core_response.parse::<u32>().ok();
        assert_eq!(record["writer_cores"], json!(cores), "{record}");
        assert_eq!(
            record.get("writer_cores_error").and_then(Value::as_str),
            cores.is_none().then_some("command_failed"),
            "{record}"
        );
        let should_probe = cores.is_some_and(|count| count > 0);
        assert_eq!(attempt.is_file(), should_probe, "{record}");
        let failures = record["failures"].as_array().unwrap();
        if !should_probe {
            assert!(record.get("load1").is_none(), "{record}");
            assert!(record.get("psi_cpu_avg10").is_none(), "{record}");
            let reported_cpu_failure = failures
                .iter()
                .filter_map(Value::as_str)
                .any(|failure| failure.starts_with("placement-cpu:"));
            assert!(!reported_cpu_failure, "{record}");
        } else if let Some(failure) = failure {
            assert!(
                failures.contains(&json!(format!("placement-cpu: {failure}"))),
                "{record}"
            );
        } else {
            assert_eq!(record["load1"], 2.5);
            assert_eq!(record["psi_cpu_avg10"], 1.5);
        }
    }
}

#[test]
fn overflow_ranks_eligible_hosts_by_cpu_and_honors_an_admitted_card_host() {
    let host = |free, load, pressure| {
        json!({
            "ssh": true, "ok": true, "fresh": true, "live_runs": 0,
            "mem_available_mb": free, "role_mb": 1024, "floor_mb": 2048,
            "disk_free_gb": 30, "writer_cores": 10, "load1": load, "psi_cpu_avg10": pressure
        })
    };
    let mut request = json!({
        "local_mem_mb": 0, "role_mb": 1024, "floor_mb": 2048,
        "public": true, "remote_first": true,
        "host_order": ["first", "second", "light", "busy", "no_disk"],
        "ready_records": {
            "first": host(4000, 3, 2), "second": host(50000, 3, 2),
            "light": host(8000, 3, 1), "busy": host(90000, 8, 0),
            "no_disk": host(8000, 1, 0)
        }
    });
    request["ready_records"]["no_disk"]["disk_free_gb"] = json!(1);
    let decision = select_overflow(request.clone());
    assert_eq!(decision["host"], "light");
    let reason = decision["reason"].as_str().unwrap();
    for detail in [
        "cpu_headroom",
        "load_per_core=0.30",
        "psi_avg10=1.00",
        "free_mb=8000",
    ] {
        assert!(reason.contains(detail), "{reason}");
    }
    request["ready_records"]["light"]["ok"] = json!(false);
    assert_eq!(select_overflow(request.clone())["host"], "first");
    request["explicit_host"] = json!("second");
    let decision = select_overflow(request.clone());
    assert_eq!(decision["host"], "second");
    assert!(decision["reason"]
        .as_str()
        .unwrap()
        .contains("explicit host"));
    request["ready_records"]["second"]["cpu_load_threshold"] = json!(0.3);
    assert_eq!(select_overflow(request.clone())["host"], "first");

    request["explicit_host"] = Value::Null;
    request["ready_records"]["first"]["placement_fallback"] = json!(true);
    request["ready_records"]["second"]["load1"] = Value::Null;
    assert_eq!(select_overflow(request.clone())["host"], "second");

    request["leg"] = json!("review-leg");
    request["ready_records"]["second"]["served_legs_checked_at"] =
        json!(pg_worker_core::run::finalize::now() - 1.0);
    request["ready_records"]["second"]["served_legs"] =
        json!({"review-leg":{"served":false,"reason":"fixture unavailable"}});
    assert_eq!(select_overflow(request)["host"], "first");
}

#[test]
fn a_public_checkout_overflows_when_local_memory_is_below_its_floor() {
    let request = json!({
        "local_mem_mb": 4000, "role_mb": 2048, "floor_mb": 3000,
        "public": true, "compare_local": null,
        "ready_records": {"worker": {
            "ssh": "fixture", "ok": true, "fresh": true, "live_runs": 0,
            "mem_available_mb": 6000, "role_mb": 2048, "floor_mb": 3000
        }}
    });
    assert_eq!(select_overflow(request)["host"], "worker");
}

#[test]
fn local_admission_keeps_a_stable_reason_with_an_explicit_host() {
    let mut request = json!({
        "local_mem_mb": 32_000, "role_mb": 1024, "floor_mb": 2048,
        "public": true, "explicit_host": "requested",
        "ready_records": {
            "requested": {"refusal": "fixture unavailable"},
            "other": {
                "ssh": "fixture", "ok": true, "fresh": true, "live_runs": 0,
                "mem_available_mb": 6000, "role_mb": 1024, "floor_mb": 2048
            }
        }
    });
    let decision = select_overflow(request.clone());
    assert!(decision["host"].is_null(), "{decision}");
    assert!(decision["reason"]
        .as_str()
        .unwrap()
        .starts_with("local room;"));
    request["ready_records"]["requested"] = request["ready_records"]["other"].clone();
    assert_eq!(select_overflow(request.clone())["host"], "requested");
    request["remote_required"] = json!(true);
    request["ready_records"]["requested"] = json!({"refusal": "fixture unavailable"});
    assert_eq!(select_overflow(request)["host"], "other");

    let local = select_overflow(json!({
        "local_mem_mb": 32_000, "role_mb": 1024, "floor_mb": 2048,
        "public": true, "local_host": "fixture", "explicit_host": "fixture"
    }));
    assert!(local["host"].is_null(), "{local}");
    let reason = local["reason"].as_str().unwrap();
    assert_eq!(reason.split(';').next(), Some("local room"));
    assert!(reason.contains("; explicit host"), "{local}");
}

#[test]
fn example_profile_inherits_the_configured_cpu_threshold() {
    let checkout = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut request = json!({
        "local_mem_mb": 0, "role_mb": 1024, "floor_mb": 2048,
        "public": true, "explicit_host": "example-host", "profile_checkout": checkout,
        "ready_records": {
            "example-host": {
                "ssh": true, "ok": true, "fresh": true, "live_runs": 0,
                "mem_available_mb": 8000, "role_mb": 1024, "floor_mb": 2048,
                "disk_free_gb": 30, "writer_cores": 10, "load1": 7.0
            }
        }
    });
    request["ready_records"]["other"] = request["ready_records"]["example-host"].clone();
    request["ready_records"]["other"]["load1"] = json!(2.0);
    assert_eq!(select_overflow(request.clone())["host"], "example-host");

    request["ready_records"]["example-host"]["cpu_load_threshold"] = json!(0.65);
    let decision = select_overflow(request);
    assert_eq!(decision["host"], "other");
    assert!(decision["reason"]
        .as_str()
        .unwrap()
        .contains("cpu_busy threshold=0.65"));
}

#[test]
fn placement_reads_cpu_from_the_admitted_readiness_snapshot() {
    let readiness = tempfile::tempdir().unwrap();
    let projection = |memory| {
        json!({
            "ssh": "fixture", "ok": true, "fresh": true, "live_runs": 0,
            "mem_available_mb": memory, "role_mb": 1024, "floor_mb": 2048,
            "disk_free_gb": 30, "writer_cores": 10
        })
    };
    let a = projection(20_000);
    let b = projection(8_000);
    let now = std::time::SystemTime::now();
    let checked = chrono::DateTime::<chrono::Utc>::from(now).to_rfc3339();
    let write = |name: &str, mut row: Value, load: f64| {
        row["host"] = json!(name);
        row["checked_at"] = json!(checked);
        row["load1"] = json!(load);
        row["psi_cpu_avg10"] = json!(2.0);
        std::fs::write(
            readiness.path().join(format!("{name}.json")),
            row.to_string(),
        )
        .unwrap();
    };
    write("a", a.clone(), 8.0);
    write("b", b.clone(), 1.0);
    let request = json!({
        "local_mem_mb": 0, "role_mb": 1024, "floor_mb": 2048,
        "public": true, "remote_first": true,
        "readiness_dir": readiness.path(), "ready_records": {"a": a, "b": b}
    });
    let decision = select_overflow(request.clone());
    assert_eq!(decision["host"], "b");
    assert!(decision["reason"]
        .as_str()
        .unwrap()
        .contains("load_per_core=0.10"));

    write("b", projection(7_000), 4.0);
    let decision = select_overflow(request);
    assert_eq!(decision["host"], "b");
    assert!(!decision["reason"]
        .as_str()
        .unwrap()
        .contains("load_per_core=0.40"));
}
