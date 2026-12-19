use super::*;
use serde_json::json;
use std::fs;

#[test]
fn killed_affected_runner_releases_helpers_even_without_a_terminal_record() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let proc = root.join("proc");
    fs::create_dir(&proc).unwrap();
    let stat = |pid: u32| format!("{pid} (fixture) S 1 {pid} {}12 0\n", "0 ".repeat(16));
    let mut stopped = Vec::new();
    for (owner, helper) in [(700, 800), (701, 801)] {
        let id = format!("run-fixture{owner}");
        let run = root.join("runs").join(&id);
        fs::create_dir_all(&run).unwrap();
        let row = run.join("record.json");
        fs::write(&row, json!({
            "run_id": id, "run_kind": "affected-tests", "status": "running", "pid": owner, "pid_start": 12
        }).to_string()).unwrap();
        let child = proc.join(helper.to_string());
        fs::create_dir(&child).unwrap();
        fs::write(child.join("stat"), stat(helper)).unwrap();
        fs::write(child.join("cmdline"), b"python\0-m\0pytest\0").unwrap();
        fs::write(
            child.join("environ"),
            format!("{OWNER_ENV}={}\0", row.display()),
        )
        .unwrap();
    }
    fs::create_dir(proc.join("700")).unwrap();
    fs::write(proc.join("700/stat"), stat(700)).unwrap();
    sweep_with(&proc, root, &["pytest"], 10, true, |pid, _, _| {
        stopped.push(pid);
        true
    })
    .unwrap();
    assert_eq!(stopped, [801]);

    fs::write(proc.join("801/cmdline"), b"python\0-c\0fixture worker\0").unwrap();
    let mut stopped = Vec::new();
    let report = sweep_with(&proc, root, &["pytest"], 10, true, |pid, _, _| {
        stopped.push(pid);
        true
    })
    .unwrap();
    assert_eq!(stopped, [801]);
    assert_eq!(report.count, 2);
}

#[test]
fn fleet_reaper_only_stops_helpers_of_a_gone_wrapper() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let proc = root.join("proc");
    let run = root.join("runs/run-fleet");
    let record = run.join("record.json");
    fs::create_dir_all(run.join("mcp-scopes")).unwrap();
    fs::create_dir(&proc).unwrap();
    fs::write(
        &record,
        json!({
            "run_id": "run-fleet", "run_kind": "fleet-session", "status": "completed", "ended": 1
        })
        .to_string(),
    )
    .unwrap();
    let stat =
        |pid: u32, start: u64| format!("{pid} (fixture) S 1 {pid} {}{start} 0\n", "0 ".repeat(16));
    fs::create_dir(proc.join("700")).unwrap();
    fs::write(proc.join("700/stat"), stat(700, 12)).unwrap();
    for (pid, wrapper, start) in [(800, 700, 12), (801, 701, 13)] {
        let name = format!("{wrapper}-{start}");
        fs::write(
            run.join("mcp-scopes").join(format!("{name}.json")),
            json!({"pid":wrapper,"start":start}).to_string(),
        )
        .unwrap();
        let child = proc.join(pid.to_string());
        fs::create_dir(&child).unwrap();
        fs::write(child.join("stat"), stat(pid, 50)).unwrap();
        fs::write(child.join("cmdline"), b"uvx\0serena\0").unwrap();
        fs::write(
            child.join("environ"),
            format!(
                "{OWNER_ENV}={}\0PLANGRAPH_MCP_HELPER_SCOPE={name}\0",
                record.display()
            ),
        )
        .unwrap();
    }
    let mut stopped = Vec::new();
    sweep_with(&proc, root, &["serena"], 10, false, |pid, _, _| {
        stopped.push(pid);
        true
    })
    .unwrap();
    assert_eq!(stopped, [801]);
}

#[test]
fn helper_sweep_keeps_live_and_unowned_processes() {
    let fixture = tempfile::tempdir().unwrap();
    let proc = fixture.path().join("proc");
    let state = fixture.path().join("state");
    fs::create_dir(&proc).unwrap();
    let owner = |id: &str, status: &str, pid: u32, start: u64| {
        let dir = state.join("runs").join(id);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("record.json");
        fs::write(
            &path,
            json!({"run_id":id,"status":status,"pid":pid,"pid_start":start,
            "ended":(status == "completed").then_some(1)})
            .to_string(),
        )
        .unwrap();
        path
    };
    let stat = |pid: u32, start: u64, group: u32| {
        format!("{pid} (fixture) S 1 {group} {}{start} 0\n", "0 ".repeat(16))
    };
    let dead = owner("run-dead", "completed", 303, 11);
    let live = owner("run-live", "running", 304, 12);
    let late = owner("run-late", "completed", 305, 13);
    fs::create_dir(proc.join("304")).unwrap();
    fs::write(proc.join("304/stat"), stat(304, 12, 304)).unwrap();
    fs::create_dir(proc.join("305")).unwrap();
    fs::write(proc.join("305/stat"), stat(305, 13, 305)).unwrap();
    for (pid, owner) in [
        (410, Some(&dead)),
        (411, Some(&live)),
        (412, None),
        (413, Some(&late)),
    ] {
        let dir = proc.join(pid.to_string());
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("stat"), stat(pid, 100 + u64::from(pid), pid)).unwrap();
        fs::write(dir.join("cmdline"), b"node\0@playwright/mcp\0").unwrap();
        fs::write(dir.join("status"), "VmRSS:\t32 kB\n").unwrap();
        if let Some(path) = owner {
            fs::write(
                dir.join("environ"),
                format!("{OWNER_ENV}={}\0", path.display()),
            )
            .unwrap();
        }
    }
    let mut stopped = Vec::new();
    let report = sweep_with(
        &proc,
        &state,
        &["@playwright/mcp"],
        2,
        false,
        |pid, start, group| {
            stopped.push((pid, start, group));
            true
        },
    )
    .unwrap();
    assert_eq!(stopped, [(410, 510, 410)]);
    assert_eq!(report.count, 4);
    assert_eq!(report.rss_kib, 128);
    assert_eq!(report.unowned, 1);
    assert_eq!(report.signalled, 1);
    assert!(report.alarm);
}
