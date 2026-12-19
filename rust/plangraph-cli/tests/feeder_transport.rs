//! Existing Python boundary compatibility, driven by Rust tests and fake input;
//! no network, keeper mutation, spawner process or new Python source file.
#[cfg(test)]
#[path = "../../test_support/python.rs"]
mod test_python;

use plangraph_cli::feeder::*;
use serde_json::{json, Value};
use std::io::Write;
use std::process::Stdio;

#[test]
fn remote_ps_preserves_writer_identity_through_its_real_privacy_filter() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let mut child = test_python::command()
        .current_dir(root)
        .env("PYTHONPATH", root.join("src"))
        .args([
            "-c",
            r#"import json,sys
from plangraph.spawner.remote_ps import _fetch
payload=sys.stdin.read()
print(json.dumps(_fetch({'name':'remote'},lambda *args:payload)))
"#,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let payload = json!({"runs":[{"run_id":"run-remote","host":"remote","role":"implement",
        "status":"running","item_key":"plangraph:PATCH-OTHER","started":1000,"stderr":"not public"}]});
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let rows: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(rows[0]["item_key"], "plangraph:PATCH-OTHER");
    assert!(rows[0].get("stderr").is_none());
    let runs: Vec<Run> = serde_json::from_value(rows).unwrap();
    let ready = json!({"items":[{"key":"plangraph:PATCH-A","priority":9},{"key":"plangraph:BUILD-A","priority":1}]});
    assert_eq!(
        pick(&ready, &runs, &Policy::default()).unwrap().key,
        "plangraph:BUILD-A"
    );
}

#[test]
fn host_query_diagnostics_are_not_anonymous_writer_records() {
    let rows: Vec<Run> = serde_json::from_value(json!([
        {"host":"remote","status":"unknown","reason":"host unreachable"}
    ]))
    .unwrap();
    assert!(rows[0].diagnostic());
    assert!(!rows[0].writer());
    let ready = json!({"items":[{"key":"plangraph:A"}]});
    assert!(pick(&ready, &rows, &Policy::default()).is_some());
    let actual = Run {
        run_id: "run-unknown".into(),
        role: "implement".into(),
        status: "running".into(),
        ..Run::default()
    };
    assert!(actual.writer());
    assert!(pick(&ready, &[actual], &Policy::default()).is_some());
}

#[test]
fn feeder_unit_keeps_asynchronous_children_after_oneshot_exit() {
    let unit = include_str!("../../../deploy/systemd/pg-feeder.service");
    assert!(unit.contains("Type=oneshot"));
    assert!(unit.contains("KillMode=process"));
    assert!(unit.contains("feed --once"));
}

/// The scheduled shadow and its approved live cutover name their distinct commands.
#[test]
fn scheduled_shadow_has_a_documented_live_cutover() {
    let service = include_str!("../../../deploy/systemd/pg-feeder.service");
    let guide = include_str!("../../../deploy/systemd/README.md");
    assert!(service.lines().any(|line| {
        line == "ExecStart=%h/.local/bin/plangraph feed --once --dry-run --record-shadow --live-facts"
    }));
    assert!(service
        .lines()
        .any(|line| line == "Wants=network-online.target"));
    assert!(service
        .lines()
        .any(|line| line == "After=network-online.target"));
    assert!(guide.contains("## Switching a feeder from shadow to live"));
    assert!(
        guide.contains("ExecStart=\nExecStart=%h/.local/bin/plangraph feed --once --live-facts")
    );
    assert!(guide.contains("After a healthy readback and rollout approval"));
}

#[test]
fn early_admission_queue_retains_identity_host_role_and_start_time() {
    // The waiting record is saved through the service: the double keeps what it was asked to save.
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let mut command = test_python::command();
    test_python::use_cargo_binary(&mut command, "pg-spawnd");
    let out=command.current_dir(root).env("PYTHONPATH",root.join("src"))
        .args(["-c",r#"import json, os
from types import SimpleNamespace
from unittest.mock import patch
from plangraph.spawner import seat_spawn, overflow, host_ready
saved,store=[],{}
def save(record):
    saved.append(dict(record)); store[record['run_id']]=dict(record)
service=SimpleNamespace(runner=SimpleNamespace(default_cwd='.'),_save=save,result=lambda run_id: store[run_id])
os.environ.update(PLANGRAPH_ADMISSION_WAIT_S='0.5',PLANGRAPH_ADMISSION_POLL_S='0.01')
with patch.object(overflow,'registry_caps',return_value={'self':'dell','hosts':[]}), patch.object(overflow,'placement_policy',return_value=('dell',False)), patch.object(overflow,'local_limits',return_value=(3000,2048)), patch.object(seat_spawn,'resources',return_value=(0,100)), patch.object(host_ready,'local_disk_admission',return_value=(None,None)), patch.object(overflow,'ready_records',return_value={}), patch.object(overflow,'repos_public',return_value=False), patch.object(overflow,'decide',return_value=overflow.Decision(None,'low memory')):
    final=seat_spawn.admit(service,{'role':'implement'},card={'item_key':'plangraph:QUEUE-TEST','repo':'.'})
    print(json.dumps(dict(saved[0],final=final)))
"#]).output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let row: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(row["status"], "queued");
    assert_eq!(row["item_key"], "plangraph:QUEUE-TEST");
    assert_eq!(row["host"], "dell");
    assert_eq!(row["role"], "implement");
    assert!(row["started"].is_number());
    assert!(row["owner_pid"].is_number());
    let end = &row["final"];
    assert_eq!(end["status"], "refused");
    assert_eq!(end["run_id"], row["run_id"]);
    assert_eq!(end["item_key"], "plangraph:QUEUE-TEST");
    assert_eq!(end["host"], "dell");
    assert_eq!(end["started"], row["started"]);
}

#[test]
fn unit_timeout_leaves_room_after_the_tick_deadline() {
    let unit = include_str!("../../../deploy/systemd/pg-feeder.service");
    let start_timeout: u64 = unit
        .lines()
        .find_map(|line| line.strip_prefix("TimeoutStartSec="))
        .unwrap()
        .parse()
        .unwrap();
    assert!(start_timeout >= TICK_DEADLINE_SECS + 10);
}

#[cfg(target_os = "linux")]
#[test]
fn readback_surfaces_the_live_windows_probe_and_principal_without_writes() {
    use pg_worker_core::executable_test_support::write_private_executable;
    use std::{fs, process::Command};
    let d = tempfile::tempdir().unwrap();
    let at = |name: &str| d.path().join(name);
    let state = at(".local/state/plangraph/feeder");
    for dir in ["bin", "docs/specs", ".config/plangraph"] {
        fs::create_dir_all(at(dir)).unwrap();
    }
    fs::create_dir_all(&state).unwrap();
    fs::write(at(".config/plangraph/feeder.off"), "").unwrap();
    fs::write(at("token"), "fixture-token").unwrap();
    fs::write(at("rules.md"), "fixture rules").unwrap();
    fs::write(at("policy.toml"),
        "ram_per_run_bytes = 1\nram_floor_bytes = 0\nwindows_ram_floor_bytes = 0\ndisk_floor_bytes = 1\ncpu_pressure_max_percent = 100").unwrap();
    fs::write(
        at("docs/specs/AAA-1.card.yaml"),
        r#"{"cards":{"AAA-1":{"write_set":["src/a.rs"]}}}"#,
    )
    .unwrap();
    let script = |name: &str, body: &str| {
        write_private_executable(at(&format!("bin/{name}")), format!("#!/bin/sh\n{body}"));
    };
    script(
        "curl",
        r#"
case "$*" in
  *ready*) printf '{"items":[{"key":"plangraph:AAA-1","state":"open"}]}' ;;
  *attempts*) printf '[]' ;;
  *whoami*) printf '{"name":"fixture","role":"%s"}' "$FIXTURE_ROLE" ;;
  *) printf 'unexpected keeper request' >> "$HOME/unexpected"; exit 1 ;;
esac
printf '\n200'
"#,
    );
    script(
        "python3",
        r#"
case "$*" in
  *'cli ps'*) printf '{"runs":[]}' ;;
  *fetch_snapshot_rows*) printf '[{"provider":"codex","window_key":"w","remaining_percentage":80,"created_at":%s}]' "$FIXTURE_TIME" ;;
  *) printf 'unexpected adapter' >> "$HOME/unexpected"; exit 1 ;;
esac
"#,
    );
    let now = chrono::Utc::now().timestamp();
    let cache = state.join("windows-free-ram.json");
    for (role, cache_age, probe_ok, expected) in [
        ("worker", Some(0), false, "cached"),
        ("worker", Some(400), false, ""),
        ("worker", None, false, ""),
        ("worker", Some(0), true, "live"),
        ("l1", None, true, "live"),
        ("router", Some(0), true, "live"),
    ] {
        let before =
            cache_age.map(|age| json!({"free_bytes":19000000000u64,"at":now - age}).to_string());
        if let Some(contents) = &before {
            fs::write(&cache, contents).unwrap();
        } else if cache.exists() {
            fs::remove_file(&cache).unwrap();
        }
        script(
            "powershell.exe",
            if probe_ok {
                "printf x >> \"$HOME/probes\"; printf '18874368\\n'"
            } else {
                "printf x >> \"$HOME/probes\"; exit 1"
            },
        );
        let _ = fs::remove_file(at("probes"));
        let output = Command::new(env!("CARGO_BIN_EXE_plangraph"))
            .current_dir(d.path())
            .env_clear()
            .env("HOME", d.path())
            .env("PATH", at("bin"))
            .env("TMPDIR", d.path())
            .env("PLANGRAPH_HOST_NAME", "dell")
            .env("WSL_INTEROP", "fixture")
            .env("PG_URL", "http://fixture.invalid")
            .env("PG_TOKEN_FILE", at("token"))
            .env("FIXTURE_ROLE", role)
            .env("FIXTURE_TIME", now.to_string())
            .args([
                "feed",
                "--once",
                "--live-facts",
                "--readback",
                "--policy",
                "policy.toml",
                "--house-rules",
                "rules.md",
            ])
            .output()
            .unwrap();
        let row: Value = serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&output.stderr)));
        assert!(output.status.success(), "{row}");
        assert_eq!(row["dry_run"], true);
        if expected.is_empty() {
            assert_eq!(row["capacity"]["free_ram_bytes"], 0, "{row}");
        }
        assert_eq!(row["kill_switch_ignored"], true);
        assert_eq!(
            row["capacity"]["windows_ram_source"].as_str().unwrap_or(""),
            expected
        );
        assert_eq!(
            row["decision"],
            if probe_ok && role != "router" {
                "would_spawn"
            } else {
                "refused"
            }
        );
        let reasons = row["refusals"].as_array().unwrap();
        assert_eq!(
            reasons
                .iter()
                .any(|v| v.as_str().unwrap().starts_with("windows_ram_live_probe:")),
            !probe_ok
        );
        assert_eq!(
            reasons
                .iter()
                .any(|v| *v == "keeper_principal:fixture:router"),
            role == "router"
        );
        assert_eq!(fs::read(at("probes")).unwrap(), b"x");
        assert_eq!(fs::read_to_string(&cache).ok(), before);
        assert_eq!(
            fs::read_dir(&state).unwrap().count(),
            usize::from(before.is_some())
        );
        assert!(!at("unexpected").exists());
        assert!(!at(".local/share").exists());
    }
}
