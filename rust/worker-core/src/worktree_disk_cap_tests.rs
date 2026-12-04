use super::disk_bridge_with;
use crate::cargo_build_target::{Placement, BUILD_MOUNTS, PIN_ENV};

#[test]
fn disk_fixture_ignores_inherited_cargo_placement() {
    let root = tempfile::tempdir().unwrap();
    let occupied = root.path().join("occupied");
    std::fs::create_dir(&occupied).unwrap();
    let sentinel = occupied.join("sentinel");
    std::fs::write(&sentinel, b"keep").unwrap();
    let pin = serde_json::to_string(&Placement::legacy(occupied)).unwrap();

    const SELECTOR: &str =
        "worktree::disk::tests::cap::cap_cleanup_ignores_dead_records_and_ps_marks_dead_running_record_stale";
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", SELECTOR, "--color", "never"])
        .env(PIN_ENV, pin)
        .env(BUILD_MOUNTS, root.path().join("unavailable-mount"))
        .output()
        .unwrap();

    assert_eq!(std::fs::read(sentinel).unwrap(), b"keep");
    assert!(!root.path().join("occupied.plangraph-lock").exists());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains(&format!("test {SELECTOR} ... ok")),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn cap_cleanup_ignores_dead_records_and_ps_marks_dead_running_record_stale() {
    // No process-liveness proof exists off Unix (run_pids_dead), so a `running` record is
    // never dead there and keeps the cache busy; `timed_out` and `stalled` need no proof.
    let statuses = if cfg!(unix) {
        "timed_out,stalled,running"
    } else {
        "timed_out,stalled"
    };
    let result = disk_bridge_with(
        statuses,
        r#"
import json, os, subprocess, sys
from pathlib import Path
from plangraph.spawner import host_ready as h
from plangraph.spawner.service import SpawnService
from types import SimpleNamespace

root = Path(sys.argv[1])
dead = subprocess.Popen([sys.executable, '-c', 'pass'])
dead.wait()
records = [dict(status=status, pid=dead.pid, run_id=f'run-{index}') for index, status in enumerate(sys.argv[2].split(','))]
service = SpawnService(state=root / 'state')
for record in records:
    service._save(record)
target = h.shared_cargo_target()
assert target.resolve() == (root / 'target').resolve(), target
target.mkdir()
(target / 'artifact').write_bytes(b'x' * 4096)
os.environ['PLANGRAPH_CARGO_TARGET_CAP_GB'] = '0.000001'
h.disk_free_gb = lambda path: 41
print(json.dumps(dict(runs=service.ps()['runs'], refusal=h.local_disk_refusal(root / 'checkout', service), reclaimed=not target.exists())))
"#,
    );
    assert_eq!(result["reclaimed"], true);
    assert!(result["refusal"].is_null(), "{result}");
    let running = result["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["status"] == "running");
    if cfg!(unix) {
        assert_eq!(running.unwrap()["stale"], true);
    } else {
        assert!(running.is_none());
    }
}
