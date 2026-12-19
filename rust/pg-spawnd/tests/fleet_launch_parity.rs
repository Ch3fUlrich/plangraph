//! Black-box fixtures for the fleet launcher CLI.
#[cfg(target_os = "linux")]
#[path = "../../test_support/keeper_postgres.rs"]
mod keeper_postgres;
#[cfg(target_os = "linux")]
#[path = "common/spawnd_env.rs"]
mod spawnd_env;
#[cfg(target_os = "linux")]
#[path = "../../test_support/python.rs"]
mod test_python;

#[cfg(target_os = "linux")]
#[path = "fleet_launch/cpu_placement.rs"]
mod cpu_placement;
#[cfg(target_os = "linux")]
#[path = "fleet_launch/dry_run.rs"]
mod dry_run;
#[cfg(target_os = "linux")]
#[path = "fleet_launch/interrupted.rs"]
mod interrupted;
#[cfg(target_os = "linux")]
#[path = "fleet_launch/parent.rs"]
mod parent;
#[cfg(target_os = "linux")]
#[path = "fleet_launch/peers.rs"]
mod peers;
#[cfg(target_os = "linux")]
#[path = "fleet_launch/records.rs"]
mod records;
#[cfg(target_os = "linux")]
#[path = "fleet_launch/refusals.rs"]
mod refusals;
#[cfg(target_os = "linux")]
#[path = "fleet_launch/remote.rs"]
mod remote;
#[cfg(target_os = "linux")]
#[path = "fleet_launch/remote_mirror.rs"]
mod remote_mirror;
#[cfg(target_os = "linux")]
#[path = "fleet_launch/restart.rs"]
mod restart;
#[cfg(target_os = "linux")]
#[path = "fleet_launch/resume.rs"]
mod resume;
#[cfg(target_os = "linux")]
#[path = "fleet_launch/sandbox.rs"]
mod sandbox;
#[cfg(target_os = "linux")]
#[path = "fleet_launch/shadow.rs"]
mod shadow;
#[cfg(target_os = "linux")]
mod spawn_attempt_delivery;
#[cfg(target_os = "linux")]
#[path = "fleet_launch/watchdog.rs"]
mod watchdog;

#[cfg(target_os = "linux")]
fn main() {
    use std::env;
    use std::path::Path;

    let mut args = env::args();
    let invocation = args.next().unwrap();
    let name = Path::new(&invocation)
        .file_name()
        .unwrap()
        .to_str()
        .unwrap();
    let rest: Vec<String> = args.collect();
    if peers::invoke(name, rest.clone()) {
        return;
    }
    // Speak the libtest protocol nextest uses: `--list` names the tests (and no ignored test),
    // and a run filtered with `--exact` to another name runs nothing.
    let flag = |wanted: &str| rest.iter().any(|arg| arg == wanted);
    if flag("--list") {
        if !flag("--ignored") {
            println!("fleet_launch_parity: test");
            println!("fleet_launch_shadow: test");
            println!("fleet_launch_worker_liveness: test");
            println!("fleet_launch_disk_admission: test");
            println!("fleet_launch_unresolved_job: test");
        }
        return;
    }
    use sandbox::Launcher;
    let rust = Launcher::Rust(None);
    if !flag("--exact") || flag("fleet_launch_worker_liveness") {
        skips_an_unreachable_worker_for_writer_and_reviewer_sessions(&rust);
        println!("fleet_launch_worker_liveness passed");
    }
    if !flag("--exact") || flag("fleet_launch_disk_admission") {
        cpu_placement::check_disk_admission(&rust);
        println!("fleet_launch_disk_admission passed");
    }

    if !flag("--exact") || flag("fleet_launch_unresolved_job") {
        records::check_unresolved_background_job(&rust);
        println!("fleet_launch_unresolved_job passed");
    }
    if !flag("--exact") || flag("fleet_launch_shadow") {
        shadow::check_missing_seed(&rust);
        shadow::check(&rust);
        println!("fleet_launch_shadow passed");
    }
    if flag("--exact") && !rest.iter().any(|arg| arg == "fleet_launch_parity") {
        return;
    }
    resume::forwarded_respawn_uses_destination_record(&rust);
    println!("fleet-launch fixture resume::forwarded_respawn_uses_destination_record passed");
    resume::source_only_record_is_refused(&rust);
    println!("fleet-launch fixture resume::source_only_record_is_refused passed");
    resume::success_without_id_preserves_selected_id(&rust);
    println!("fleet-launch fixture resume::success_without_id_preserves_selected_id passed");
    resume::recorded_permission_mode_mismatch_is_refused(&rust);
    println!("fleet-launch fixture resume::recorded_permission_mode_mismatch_is_refused passed");
    check(&rust);
    records::check_lifecycle(&rust);
    parent::parent_session_is_recorded(&rust);
    println!("fleet-launch fixture parent_session_is_recorded passed");
    parent::invalid_parent_is_not_recorded(&rust);
    println!("fleet-launch fixture invalid_parent_is_not_recorded passed");
    interrupted::check(&rust);
    interrupted::check_counter(&rust, false);
    interrupted::check_counter(&rust, true);
    watchdog::check_launcher_contract(&rust);
    println!("fleet-launch S2 fixtures passed: interruption, ledger, shared Python/Rust counter and watchdog launch contract");

    match Launcher::find() {
        Some(Launcher::Pinned(checkout)) => {
            let python = Launcher::Pinned(checkout.clone());
            check(&python);
            let pinned_rust = Launcher::Rust(Some(checkout.clone()));
            check(&pinned_rust);
            shadow::check(&pinned_rust);
            interrupted::check(&python);
            interrupted::check_counter(&python, false);
            watchdog::check_launcher_contract(&python);
            watchdog::check(&checkout);
            println!("fleet-launch pinned Python parity passed, including watchdog recovery");
        }
        Some(Launcher::Explicit(path)) => {
            check(&Launcher::Explicit(path));
            println!("fleet-launch replacement fixtures passed");
        }
        _ => {}
    }
}

#[cfg(target_os = "linux")]
fn check(launcher: &sandbox::Launcher) {
    if matches!(launcher, sandbox::Launcher::Rust(_)) {
        records::check_batch_prompt(launcher);
        println!("fleet-launch fixture records::check_batch_prompt passed");
    }
    dry_run::check(launcher);
    refusals::check(launcher);
    records::check(launcher);
    records::check_id_resolution(launcher);
    remote::check(launcher);
    cpu_placement::check(launcher);
    if matches!(launcher, sandbox::Launcher::Rust(_)) {
        restart::check(launcher);
        refusals::check_cargo_target(launcher);
        refusals::check_cargo_target_reaches_the_child(launcher);
        records::check_router_prompt(launcher);
        check_leading_dash_prompt(launcher);
        check_failed_before_init(launcher);
    }
}

#[cfg(target_os = "linux")]
/// A coordinator's outage record excludes a worker even if its memory probe succeeds.
fn skips_an_unreachable_worker_for_writer_and_reviewer_sessions(launcher: &sandbox::Launcher) {
    use pg_worker_core::worker_host::{Observation, Store};
    use sandbox::{Sandbox, REMOTE};
    use serde_json::json;
    use std::fs;

    let s = Sandbox::new(launcher);
    s.hosts(json!([
        {"name": REMOTE, "ssh": "fixture-hop", "memory_floor_gib": 1},
        {"name": "fixture-backup", "ssh": "fixture-backup", "memory_floor_gib": 1}
    ]));
    fs::write(s.path("memory-fixture-hop"), "MemAvailable: 8388608 kB\n").unwrap();
    fs::write(
        s.path("memory-fixture-backup"),
        "MemAvailable: 4194304 kB\n",
    )
    .unwrap();
    fs::write(s.path("ssh.stdout"), "forwarded dry run\n").unwrap();
    let state = s.path("worker-state");
    let store = Store::new(&state, REMOTE).unwrap();
    for (now, ssh, expected) in [(60, false, "fixture-backup"), (120, true, REMOTE)] {
        store
            .observe_liveness(Observation {
                now,
                ssh,
                tailscale: Some(ssh),
                remote_runs: None,
                placed_runs: Default::default(),
            })
            .unwrap();
        for role in ["writer", "review"] {
            let out = s
                .launch(role)
                .arg("--dry-run")
                .env("PLANGRAPH_SPAWN_STATE", &state)
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(0), "{}", s.normalize(&out.stderr));
            assert_eq!(s.json("ssh.json")["payload"]["host"], expected);
        }
    }
}

#[cfg(target_os = "linux")]
/// A front matter opener reaches Claude as positional prompt text.
fn check_leading_dash_prompt(launcher: &sandbox::Launcher) {
    use sandbox::Sandbox;
    use serde_json::json;
    use std::fs;
    let s = Sandbox::new(launcher);
    let prompt = "---\nname: fixture\n---\nFull brief";
    fs::write(s.path("prompt"), prompt).unwrap();
    let out = s.launch("writer").output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", s.normalize(&out.stderr));
    let child = s.json("child.json");
    let rendered = sandbox::writer_prompt(prompt, sandbox::LOCAL);
    assert!(child["argv"]
        .as_array()
        .unwrap()
        .ends_with(&[json!("--"), json!(rendered)]));
}

#[cfg(target_os = "linux")]
/// A failed background job must not become the current fleet session.
fn check_failed_before_init(launcher: &sandbox::Launcher) {
    use sandbox::Sandbox;
    use serde_json::json;
    use std::fs;
    let s = Sandbox::new(launcher);
    fs::write(s.path("child.stdout"), "backgrounded 12345678\n").unwrap();
    s.write_json(
        "home/.claude/jobs/12345678/state.json",
        json!({"state":"failed", "detail":"exit 1 before init"}),
    );
    let out = s.launch("writer").output().unwrap();
    s.expect(
        &out,
        2,
        "backgrounded 12345678\n",
        "fleet-launch: FAILED no session for writer-0001: exit 1 before init\n",
    );
    assert!(!s.path("state/launch/writer.json").exists());
    assert!(!s.path("state/launch/sessions/writer-0001.json").exists());
}

#[cfg(target_os = "linux")]
/// Deliver the actual preview payload with a caller-local brief path the peer cannot read.
fn check_destination_preview(s: &sandbox::Sandbox, wire: &serde_json::Value) {
    use std::fs;
    use std::io::Write;
    use std::process::{Command, Stdio};

    let prompt = fs::read_to_string(s.path("prompt")).unwrap();
    fs::remove_file(s.path("prompt")).unwrap();
    let mut cmd = Command::new(spawnd_env::spawnd_binary());
    s.isolate(&mut cmd);
    let mut child = cmd
        .args(["session", "--forwarded-dry-run"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(wire.as_str().unwrap().as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        s.normalize(&output.stderr)
    );
    let preview = s.normalize(&output.stdout);
    assert!(
        preview.contains("--remote-control writer-0000"),
        "{preview}"
    );
    assert!(
        preview.contains(&format!(
            "<{} chars>",
            sandbox::writer_prompt(&prompt, sandbox::LOCAL)
                .chars()
                .count()
        )),
        "{preview}"
    );
    s.no_launch();
    fs::write(s.path("prompt"), prompt).unwrap();
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("fleet-launch parity skipped: requires Linux");
}
