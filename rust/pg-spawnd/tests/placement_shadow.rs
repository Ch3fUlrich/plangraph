use serde_json::{json, Value};
use std::{fs, process::Command};

fn host(name: &str, controller: bool, avail_mb: u64, load: f64, cpus: u64, disk_gb: u64) -> Value {
    json!({
        "host":name, "ts":1000, "reachable":true, "placement_open":true, "controller":controller,
        "mem_total_mb":65536, "mem_available_mb":avail_mb, "mem_floor_mb":2048,
        "cpus":cpus, "load1":load, "load5":load, "swap_used_mb":0,
        "swap_in_pages_per_s":0.0, "psi_mem_avg10":0.0, "psi_cpu_avg10":0.0,
        "work_free_bytes":disk_gb << 30, "cargo_free_bytes":disk_gb << 30,
        "capabilities":{
            "checked_at":1000, "sandbox_ok":true, "tools_ok":true, "tokens_ok":true,
            "trust_ok":true, "cargo_tools_ok":true, "keeper_ok":true,
            "run_root_ok":true, "target_dir_ok":true
        }
    })
}

fn place(dir: &std::path::Path, class: &str, demand_mb: u64, hosts: Vec<Value>) -> Value {
    let readings = dir.join("readings.json");
    fs::write(
        &readings,
        json!({"now":1000, "class":class, "demand":{"mem_mb":demand_mb,"cores":2.0}, "hosts":hosts})
            .to_string(),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_pg-spawnd"))
        .env_clear()
        .args(["place", "--json", "--readings"])
        .arg(&readings)
        .arg("--log")
        .arg(dir.join("decisions.jsonl"))
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn compile_run_leaves_the_controller_for_the_host_with_most_headroom() {
    let dir = tempfile::tempdir().unwrap();
    let hosts = |controller_mb| {
        vec![
            host("ctl", true, controller_mb, 0.5, 8, 200),
            host("small", false, 12_288, 0.5, 8, 200),
            host("big", false, 49_152, 0.5, 16, 200),
        ]
    };
    // Below its 6 GiB reserve, and with plenty of memory, the controller never takes a compile.
    for controller_mb in [5_000, 40_000] {
        let choice = place(dir.path(), "cargo_test", 4096, hosts(controller_mb));
        assert_eq!(choice["host"], "big", "{controller_mb}");
        assert_eq!(
            choice["refusals"][0]["reason"],
            "heavy command refused on controller"
        );
        assert!(choice["inputs"]["ctl"]
            .as_str()
            .unwrap()
            .contains(&format!("mem_available_mb={controller_mb}")));
    }
    let log = fs::read_to_string(dir.path().join("decisions.jsonl")).unwrap();
    let lines: Vec<Value> = log
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["class"], "cargo_test");
    assert_eq!(lines[0]["decision"]["host"], "big");
    assert!(lines[0]["decision"]["inputs"]["big"]
        .as_str()
        .unwrap()
        .contains("load_per_core=0.03 work_free_gb=200"));
}

#[test]
fn writer_prefers_a_ready_remote_host_and_keeps_the_controller_as_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let ctl = |mb| host("ctl", true, mb, 0.5, 8, 200);
    let remote = host("remote", false, 30_000, 0.5, 8, 200);
    // A ready remote host takes the writer whatever the controller has free.
    for mb in [5_000, 16_000] {
        let choice = place(dir.path(), "writer", 2048, vec![ctl(mb), remote.clone()]);
        assert_eq!(choice["host"], "remote", "{mb}");
        assert!(choice["inputs"]["ctl"]
            .as_str()
            .unwrap()
            .contains(&format!("mem_available_mb={mb}")));
    }
    // 6144 reserve + 2048 floor + 2048 demand needs 10 GiB on the controller.
    assert_eq!(
        place(dir.path(), "writer", 2048, vec![ctl(16_000)])["host"],
        "ctl"
    );
    let refused = place(dir.path(), "writer", 2048, vec![ctl(5_000)]);
    assert!(refused["host"].is_null());
    assert!(refused["refusals"][0]["reason"]
        .as_str()
        .unwrap()
        .starts_with("mem 5000 MiB"));
}

/// A hook-trust failure closes a writer slot while preserving review readiness.
#[test]
fn review_remains_placeable_when_hook_trust_fails() {
    let dir = tempfile::tempdir().unwrap();
    let mut worker = host("remote", false, 30_000, 0.5, 8, 200);
    worker["capabilities"]["trust_ok"] = json!(false);
    assert_eq!(
        place(dir.path(), "reviewer", 2048, vec![worker.clone()])["host"],
        "remote"
    );
    let refused = place(dir.path(), "writer", 2048, vec![worker]);
    assert!(refused["host"].is_null());
    assert!(refused["refusals"][0]["reason"]
        .as_str()
        .unwrap()
        .contains("trust"));
}

#[test]
fn unwritable_log_keeps_the_placement_decision() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("decisions.jsonl")).unwrap();
    let choice = place(
        dir.path(),
        "writer",
        2048,
        vec![host("remote", false, 30_000, 0.5, 8, 200)],
    );
    assert_eq!(choice["host"], "remote");
}
