//! Shared placement scenarios for the binary and integration test entry points.
use serde_json::json;
use std::{env, path::Path, process::Command};

/// Preview placement against the checkout's policy binary and a fixed fixture host.
pub(super) fn check(mut command: Command, root: &Path) {
    let test_name = module_path!().split_once("::").unwrap().1;
    let hardware_command = json!([
        env::current_exe().unwrap(),
        "--exact",
        format!("{test_name}::emit_hardware"),
        "--nocapture"
    ]);
    let output = command
        .current_dir(root)
        .env("PYTHONPATH", root.join("src"))
        // Preview a new placement even when the parent writer was already placed.
        .env("PLANGRAPH_HOST_NAME", "primary")
        .env_remove("PLANGRAPH_PLACED_HOST")
        .env("FIXTURE_HARDWARE_CMD", hardware_command.to_string())
        .env("PG_TEST_PLACEMENT_HARDWARE", "1")
        .args(["-c", SCENARIOS])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Supply hardware for one writer place regardless of the runner's CPU or RAM.
#[test]
fn emit_hardware() {
    if env::var_os("PG_TEST_PLACEMENT_HARDWARE").is_none() {
        return;
    }
    println!("{}", json!([8, 12 * 1024]));
    std::process::exit(0);
}

const SCENARIOS: &str = r#"
from unittest.mock import patch
from pathlib import Path
from types import SimpleNamespace
from plangraph.spawner import seat_spawn as s, overflow as o, host_ready as h
row = dict(ssh='other', ok=True, fresh=True, live_runs=0, mem_available_mb=17000, role_mb=2048, floor_mb=3000, disk_free_gb=6, sandbox_ok=True)
opts = dict(card={}, prompt='brief')
card = dict(run_kind='native-codex', base_ref='refs/heads/main')
with patch.object(o, 'registry_caps', return_value={'self':'primary','hosts':[]}), patch.object(o, 'local_limits', return_value=(2048,3000)), patch.object(s, 'resources', return_value=(0,1000)), patch.object(o, 'ready_records', return_value={'other':row}), patch.object(o, 'repos_public', return_value=True), patch.object(h, 'cargo_target_size_gb', return_value=0.0):
    placed = s.admit(SimpleNamespace(runner=SimpleNamespace(), state=Path('/nonexistent-state'), ps=lambda: {'runs': []}), opts, card=card, preview=True)
    assert placed['host'] == 'other', placed
    row['disk_free_gb'] = 4
    refused = s.admit(SimpleNamespace(runner=SimpleNamespace(), state=Path('/nonexistent-state'), ps=lambda: {'runs': []}), opts, card=card, preview=True)
    assert refused['host'] != 'other', refused
    row.update(disk_free_gb=6)
    row.pop('refusal', None)
    card['repo'] = '/nonexistent-controller-repo'
    with patch.object(o, 'placement_policy', return_value=('primary',True)), patch('shutil.disk_usage', side_effect=FileNotFoundError):
        placed = s.admit(SimpleNamespace(runner=SimpleNamespace(), state=Path('/nonexistent-state'), ps=lambda: {'runs': []}), opts, card=card, preview=True)
        assert placed['host'] == 'other', placed
        row['refusal'] = 'stale readiness'
        row.pop('disk_free_gb')
        refused = s.admit(SimpleNamespace(runner=SimpleNamespace(), state=Path('/nonexistent-state'), ps=lambda: {'runs': []}), opts, card=card, preview=True)
        assert row['refusal'] == 'stale readiness', row
        assert refused['host'] is None and refused['reason'] == 'no_ready_host: local host is orchestration-only; refused: other: stale readiness', refused
    # A local host that is not orchestration-only still reports the disk measurement failure.
    with patch.object(o, 'placement_policy', return_value=('primary',False)), patch('shutil.disk_usage', side_effect=FileNotFoundError), patch.object(o, 'local_writer_hardware', return_value=o.json.loads(o.subprocess.check_output(o.json.loads(o.os.environ['FIXTURE_HARDWARE_CMD'])).splitlines()[-1])):
        refused = s.admit(SimpleNamespace(runner=SimpleNamespace(), state=Path('/nonexistent-state'), ps=lambda: {'runs': []}), opts, card=card, preview=True)
        assert refused['host'] == 'primary' and refused['reason'].startswith('disk_low: measurement or configuration unavailable'), refused
"#;
