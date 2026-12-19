//! `plangraph fast-checks --dispatch`: registry placement, transport outcomes and reporting.

#[cfg(unix)]
#[path = "support/fast_check_remap.rs"]
mod remap;
#[path = "support/fast_check_paths.rs"]
mod runtime_paths;

use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

fn host(dir: &Path, id: &str, transport: &str, mem_floor_mb: u64) -> Value {
    json!({
        "id": id, "class": "worker", "aliases": [],
        "transport": transport, "os": if cfg!(windows) { "windows" } else { "linux" },
        "state_dir": dir.to_str().unwrap(),
        "caps": {"max_runs": 4, "max_writers": 2, "max_seats": 2,
                 "max_sessions": 5, "mem_floor_mb": mem_floor_mb},
        "warmup": {"warmup_s": 1, "ramp_mb": {}},
        "session_mb": 1, "roles": [], "repos": {"plangraph": {
            "root": dir.to_str().unwrap(), "worktrees_root": dir.join("trees").to_str().unwrap(),
            "remote": "example", "import_roots": [], "cache_env": {}}}
    })
}
fn registry(dir: &Path, hosts: Vec<Value>) -> PathBuf {
    let doc = json!({"version": 1, "self": "worker-a", "hosts": hosts});
    let path = dir.join("hosts.json");
    fs::write(&path, doc.to_string()).unwrap();
    path
}
fn dispatch(dir: &Path, hosts: &Path) -> Command {
    let mut command = Command::new(runtime_paths::plangraph_binary());
    command
        .args(["fast-checks", "--dispatch", "--registry"])
        .arg(hosts)
        .args(["--repo", "plangraph", "--log"])
        .arg(dir.join("dispatch.log"));
    command
}

/// The dispatch entry point launches the executable from the extracted archive.
#[cfg(unix)]
#[test]
fn dispatch_uses_remapped_cli() {
    remap::check("dispatch_uses_remapped_cli", |root| {
        let output = dispatch(&root, &root.join("hosts.json"))
            .current_dir(&root)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            String::from_utf8(output.stdout).unwrap().trim_end(),
            root.to_str().unwrap()
        );
    });
}

#[test]
fn dispatch_report_counts_busy_attempts_apart_from_test_failures() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("dispatch.log");
    fs::write(
        &log,
        concat!(
            "{\"host\":\"a\",\"attempt\":1,\"verdict\":\"host_busy\"}\n",
            "{\"host\":\"b\",\"attempt\":2,\"verdict\":\"pass\"}\n",
            "{\"host\":\"a\",\"attempt\":1,\"verdict\":\"test_failure\"}\n",
        ),
    )
    .unwrap();
    let report = Command::new(runtime_paths::plangraph_binary())
        .args(["fast-checks", "--dispatch", "--report"])
        .arg(&log)
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8(report.stdout).unwrap().trim(),
        r#"{"passed":1,"host_busy":1,"test_failure":1,"ignored":0}"#
    );
}

#[test]
fn dispatch_refuses_a_host_below_its_memory_floor() {
    let dir = tempfile::tempdir().unwrap();
    let hosts = registry(
        dir.path(),
        vec![host(dir.path(), "worker-a", "keeper", u64::MAX)],
    );
    let result = dispatch(dir.path(), &hosts)
        .args(["--", "true"])
        .output()
        .unwrap();
    assert!(!result.status.success());
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(stderr.contains("worker-a: MemAvailable"), "{stderr}");
    assert!(!dir.path().join("dispatch.log").exists());
}

#[cfg(unix)]
mod fake_ssh {
    use super::*;
    use pg_worker_core::executable_test_support::{spawn, write_script};
    use std::{
        process::{ExitStatus, Stdio},
        thread,
        time::{Duration, Instant, SystemTime, UNIX_EPOCH},
    };

    const BUSY_LINE: &str = r#"{"reason":"host_busy"}"#;
    const SSH: &str = r#"#!/usr/bin/python3
import fcntl
import json
import os
from pathlib import Path
import shlex
import sys
import time

root = Path(os.environ['PLANGRAPH_DISPATCH_FIXTURE'])
assert len(sys.argv) == 8 and sys.argv[1:6] == ['-o', 'BatchMode=yes', '-o', 'ConnectTimeout=5', '--']
host, command = sys.argv[6], shlex.split(sys.argv[7])
plan = dict(json.loads((root / 'plan.json').read_text()))[host]
checked = root / 'checked'
phase = 2 if checked.exists() else 1

def record(event, **data):
    with (root / 'wire.jsonl').open('a') as log:
        fcntl.flock(log, fcntl.LOCK_EX)
        log.write(json.dumps(dict(event=event, host=host, phase=phase,
                                  monotonic_ns=time.monotonic_ns(), **data)) + '\n')
        log.flush()

def wait_for(ready):
    deadline = time.monotonic() + 12
    while not ready():
        if time.monotonic() >= deadline:
            record('fixture_guard')
            sys.exit(98)
        time.sleep(0.005)

def publish_pid(path):
    pending = path.with_suffix('.pending')
    pending.write_text(str(os.getpid()))
    pending.rename(path)

def reaped(pid):
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return True
    return False

if command == ['pg-spawnd', 'probe', '--json', '--host-id', host]:
    mode = plan.get('mode', 'prompt')
    record('probe_start', mode=mode)
    checkpoint, release = root / 'checkpoint', root / 'release'
    if mode == 'first':
        record('checkpoint')
        checkpoint.touch()
        wait_for(release.exists)
        pid = int(release.read_text())
        # Wait for b's SSH process to be reaped before sending a's sample.
        wait_for(lambda: reaped(pid))
        record('fixture_release')
    elif mode == 'second':
        wait_for(checkpoint.exists)
        record('second_ready')
    elif mode == 'hold':
        time.sleep(0.5)
    load = plan.get('retry_load', plan['load']) if phase == 2 else plan['load']
    cpus = plan.get('cpus', 4)
    print(json.dumps(dict(host_id=host, os='linux', mem_total_mb=2048,
                          mem_available_mb=1024, swap_total_mb=0, swap_free_mb=0,
                          cpus=cpus, load1=load, load5=None, load15=None, ts_ms=1)), flush=True)
    if mode == 'stall':
        record('probe_stall', load=load, cpus=cpus)
        publish_pid(root / (host + '.stall'))
        if host == 'b':
            peer = root / 'a.stall'
            wait_for(peer.exists)
            record('stall_peer', a_alive=not reaped(int(peer.read_text())))
        time.sleep(12)
    record('probe_result', load=load, cpus=cpus)
    if mode == 'second':
        publish_pid(release)
else:
    assert command == ['cd', str(root), '&&', 'fixture-check'], command
    record('check_start')
    output = plan.get('output', 'fixture check passed')
    code = plan.get('exit', 0)
    print(output, flush=True)
    checked.touch()
    record('check_result', code=code, output=output)
    sys.exit(code)
"#;

    struct Trace {
        status: ExitStatus,
        stdout: String,
        stderr: String,
        wire: Vec<Value>,
        attempts: Vec<Value>,
    }

    impl Trace {
        fn hosts(&self, event: &str, phase: u64) -> Vec<&str> {
            self.wire
                .iter()
                .filter(|row| row["event"] == event && row["phase"] == phase)
                .map(|row| row["host"].as_str().unwrap())
                .collect()
        }

        fn checks(&self) -> Vec<&str> {
            self.wire
                .iter()
                .filter(|row| row["event"] == "check_start")
                .map(|row| row["host"].as_str().unwrap())
                .collect()
        }

        fn selected(&self, expected: &[(&str, &str, &str)]) {
            assert_eq!(
                self.checks(),
                expected
                    .iter()
                    .map(|&(host, _, _)| host)
                    .collect::<Vec<_>>()
            );
            let attempts: Vec<_> = expected.iter().enumerate().map(|(index, &(host, verdict, load))| {
                let reason = format!("cpu_headroom load_per_core={load} psi_avg10=unknown free_mb=1024");
                json!({"host": host, "attempt": index + 1, "verdict": verdict, "reason": reason})
            }).collect();
            assert_eq!(self.attempts, attempts);
        }
    }
    fn rows(path: &Path) -> Vec<Value> {
        match fs::read_to_string(path) {
            Ok(text) => text
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => panic!("{}: {error}", path.display()),
        }
    }
    fn run(case: &str, plan: &[(&str, Value)]) -> Trace {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let bin = root.join("bin");
        fs::create_dir(&bin).unwrap();
        write_script(&bin, "ssh", SSH);
        let names: Vec<_> = plan.iter().map(|(name, _)| *name).collect();
        fs::write(root.join("plan.json"), serde_json::to_vec(plan).unwrap()).unwrap();
        let hosts = std::iter::once(host(&root, "worker-a", "keeper", u64::MAX))
            .chain(names.iter().map(|name| host(&root, name, "ssh", 1024)))
            .collect();
        let mut command = dispatch(&root, &registry(&root, hosts));
        // The child's entire search path is the fake boundary. The self entry is
        // excluded because stock local capacity reads actual system facts.
        command
            .env_clear()
            .env("PATH", &bin)
            .env("TMPDIR", &root)
            .env("PLANGRAPH_DISPATCH_FIXTURE", &root)
            .args(["--hosts", &names.join(","), "--", "fixture-check"])
            .stdin(Stdio::null())
            .stdout(fs::File::create(root.join("stdout")).unwrap())
            .stderr(fs::File::create(root.join("stderr")).unwrap());
        let utc_start_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis();
        let start = Instant::now();
        let mut child = spawn(&mut command).unwrap();
        let (status, guard) = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break (status, false);
            }
            // Stock can spend two whole operation caps on separate stalled probes.
            if start.elapsed() >= Duration::from_secs(24) {
                let _ = child.kill();
                break (child.wait().unwrap(), true);
            }
            thread::sleep(Duration::from_millis(5));
        };
        let elapsed_us = start.elapsed().as_micros();
        let trace = Trace {
            status,
            stdout: fs::read_to_string(root.join("stdout")).unwrap(),
            stderr: fs::read_to_string(root.join("stderr")).unwrap(),
            wire: rows(&root.join("wire.jsonl")),
            attempts: rows(&root.join("dispatch.log")),
        };
        eprintln!(
            "dispatch-proof {}",
            json!({
                "case": case, "utc_start_ms": utc_start_ms, "elapsed_us": elapsed_us,
                "outer_guard": guard, "registry_order": names, "plan": plan,
                "cli_exit": status.code(), "stdout": trace.stdout, "stderr": trace.stderr,
                "wire": trace.wire, "attempts": trace.attempts,
            })
        );
        assert!(!guard, "dispatch fixture exceeded its outer guard");
        trace
    }

    #[test]
    fn dispatch_overlaps_probes_and_keeps_the_registry_order_tie_winner() {
        let trace = run(
            "overlap_tie",
            &[
                ("a", json!({"mode": "first", "load": 1.0})),
                ("b", json!({"mode": "second", "load": 2.0, "cpus": 8})),
            ],
        );
        assert_eq!(trace.hosts("checkpoint", 1), ["a"]);
        assert_eq!(trace.hosts("second_ready", 1), ["b"]);
        assert_eq!(
            trace.hosts("fixture_release", 1),
            ["a"],
            "a reached its checkpoint but could not finish until b started and was reaped"
        );
        assert_eq!(trace.hosts("probe_result", 1), ["b", "a"]);
        assert!(trace.status.success(), "{}", trace.stderr);
        trace.selected(&[("a", "pass", "0.25")]);
    }

    #[test]
    fn dispatch_does_not_retry_an_ssh_255_with_a_complete_busy_line() {
        let trace = run(
            "ssh_255",
            &[
                ("a", json!({"load": 0.1, "exit": 255, "output": BUSY_LINE})),
                ("b", json!({"load": 0.2})),
            ],
        );
        assert_eq!(trace.checks(), ["a"]);
        assert!(trace.hosts("probe_start", 2).is_empty());
        assert!(!trace.status.success());
    }

    #[test]
    fn dispatch_caps_the_number_of_probes_in_flight_on_the_wire() {
        let plan =
            ["a", "b", "c", "d", "e"].map(|name| (name, json!({"mode": "hold", "load": 1.0})));
        let trace = run("wave_cap", &plan);
        let mut active = 0;
        for row in &trace.wire {
            match row["event"].as_str().unwrap() {
                "probe_start" => active += 1,
                "probe_result" => active -= 1,
                "check_start" => assert_eq!(active, 0),
                _ => (),
            }
            assert!((0..=3).contains(&active), "probe count {active} at {row}");
        }
        let mut finished = trace.hosts("probe_result", 1);
        finished.sort_unstable();
        assert_eq!(finished, ["a", "b", "c", "d", "e"]);
        assert!(trace.status.success(), "{}", trace.stderr);
        trace.selected(&[("a", "pass", "0.25")]);
    }

    #[test]
    fn dispatch_uses_a_healthy_host_after_timed_out_probes() {
        let trace = run(
            "dual_timeout",
            &[
                ("a", json!({"mode": "stall", "load": 0.0})),
                ("b", json!({"mode": "stall", "load": 0.0})),
                ("c", json!({"load": 1.0})),
            ],
        );
        let mut stalled = trace.hosts("probe_stall", 1);
        stalled.sort_unstable();
        assert_eq!(stalled, ["a", "b"]);
        assert_eq!(trace.hosts("probe_result", 1), ["c"]);
        assert!(trace.hosts("probe_start", 2).is_empty());
        assert!(trace.status.success(), "{}", trace.stderr);
        trace.selected(&[("c", "pass", "0.25")]);
    }

    #[test]
    fn dispatch_resamples_only_remaining_hosts_after_a_completed_busy_check() {
        let trace = run(
            "busy_refresh",
            &[
                ("a", json!({"load": 1.0, "exit": 1, "output": BUSY_LINE})),
                ("b", json!({"load": 2.0, "retry_load": 3.2})),
                ("c", json!({"load": 3.0, "retry_load": 2.4})),
            ],
        );
        for (phase, expected) in [(1, &(["a", "b", "c"])[..]), (2, &(["b", "c"])[..])] {
            let mut finished = trace.hosts("probe_result", phase);
            finished.sort_unstable();
            assert_eq!(finished.as_slice(), expected);
        }
        assert!(trace.status.success(), "{}", trace.stderr);
        trace.selected(&[("a", "host_busy", "0.25"), ("c", "pass", "0.60")]);
    }

    #[test]
    fn dispatch_uses_the_ordinary_failure_exit_and_does_not_retry() {
        let trace = run(
            "ordinary_failure",
            &[
                ("a", json!({"load": 0.1, "exit": 7})),
                ("b", json!({"load": 0.2})),
            ],
        );
        trace.selected(&[("a", "test_failure", "0.03")]);
        assert!(trace.hosts("probe_start", 2).is_empty());
        assert!(!trace.status.success());
        assert_eq!(trace.stdout, "fixture check passed\n");
        let stderr = &trace.stderr;
        assert!(stderr.contains("failed with exit 7"), "{stderr}");
    }
}
