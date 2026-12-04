use super::*;
use pg_worker_core::{hosts::Role, run::record::new_run_id};
use std::os::unix::process::CommandExt;

fn seed_running(root: &Path, run: &str, pid: u32, started: u64, group: Option<&Path>) {
    let identity = json!({"pid":pid, "start_time":started, "group":group, "pgid":pid});
    RunRecord::create(
        root,
        run,
        "fixture",
        json!({
            "role":"implement",
            "proc":identity,
            "attempts":[{"started":1.0, "status":"running", "proc":identity, "leg":{}}]
        })
        .as_object()
        .unwrap()
        .clone(),
        Status::Running,
        1.0,
    )
    .unwrap();
    slots::with_table(root, Duration::from_secs(2), |table| {
        table.active.push(slots::ActiveSlot {
            run_id: run.into(),
            pid,
            start_time: started,
            role: Role::Implement,
            class: slots::SlotClass::Writer,
            repo_id: "fixture".into(),
            seat_slot: None,
            group: group.map(|path| path.to_str().unwrap().into()),
            reservation_mb: 1,
            created_ms: 1000,
            bound: true,
        });
    })
    .unwrap();
}

fn guard() -> Guard {
    Guard {
        stop: Arc::new(AtomicBool::new(false)),
        thread: None,
        _owner: None,
    }
}

fn active(root: &Path) -> Vec<slots::ActiveSlot> {
    slots::with_table(root, Duration::from_secs(2), |table| table.active.clone()).unwrap()
}

#[test]
fn startup_reclaims_a_gone_no_scope_run() {
    let state = StateDir::new();
    let run = new_run_id();
    seed_running(&state.0, &run, i32::MAX as u32, 42, None);
    start(&state.0, &mut guard()).unwrap();
    let record = RunRecord::read(&state.0, &run).unwrap();
    assert_eq!(record.status(), Some(Status::Orphaned));
    assert_eq!(record.get("attempts").unwrap()[0]["how"], "gone");
    assert!(active(&state.0).is_empty());
}

#[test]
fn startup_frees_the_slot_of_a_settled_orphan_whose_group_is_gone() {
    use crate::reconcile_backend::native::TEST_ROOT;
    struct RestoreRoot;
    impl Drop for RestoreRoot {
        fn drop(&mut self) {
            TEST_ROOT.with(|value| *value.borrow_mut() = None);
        }
    }
    let state = StateDir::new();
    let cgroups = state.0.join("cgroups");
    TEST_ROOT.with(|value| *value.borrow_mut() = Some(cgroups.clone()));
    let _restore = RestoreRoot;
    let run = new_run_id();
    // SAFETY: reading the current user ID has no preconditions.
    let uid = unsafe { libc::geteuid() };
    let missing_group = cgroups.join(format!("user.slice/user-{uid}.slice/pg-{run}.scope"));
    seed_running(&state.0, &run, i32::MAX as u32, 42, Some(&missing_group));
    let temp = state.0.join("slots.json.tmp");
    std::fs::create_dir(&temp).unwrap();
    assert!(matches!(
        start(&state.0, &mut guard()),
        Err(ReconcileError::Io)
    ));
    assert_eq!(
        RunRecord::read(&state.0, &run).unwrap().status(),
        Some(Status::Orphaned)
    );
    assert_eq!(active(&state.0)[0].run_id, run);
    std::fs::remove_dir(temp).unwrap();
    start(&state.0, &mut guard()).unwrap();
    assert!(active(&state.0).is_empty());
}

#[test]
fn the_watcher_releases_the_slot_of_an_adopted_run_that_ends() {
    use std::process::{Child, Command, Stdio};
    struct Reap(Child);
    impl Drop for Reap {
        fn drop(&mut self) {
            if matches!(self.0.try_wait(), Ok(None)) {
                let _ = self.0.kill();
            }
            let _ = self.0.wait();
        }
    }
    let state = StateDir::new();
    let run = new_run_id();
    let mut child = Reap(
        Command::new("sh")
            .args(["-c", "read -r line"])
            .stdin(Stdio::piped())
            .process_group(0)
            .spawn()
            .unwrap(),
    );
    let pid = child.0.id();
    let started =
        pg_worker_core::run::group_unix::proc_start_time(Path::new("/proc"), pid).unwrap();
    seed_running(&state.0, &run, pid, started, None);
    let (send, attempts) = std::sync::mpsc::channel();
    let mut guard = guard();
    start_releasing(&state.0, &mut guard, move |root, pending| {
        let result = bindings::release_watched(root, pending);
        if !pending.is_empty() {
            let _ = send.send(result.is_ok());
        }
        result
    })
    .unwrap();
    let temp = state.0.join("slots.json.tmp");
    std::fs::create_dir(&temp).unwrap();
    drop(child.0.stdin.take());
    child.0.wait().unwrap();
    assert!(!attempts.recv_timeout(Duration::from_secs(8)).unwrap());
    assert_eq!(
        RunRecord::read(&state.0, &run).unwrap().status(),
        Some(Status::Orphaned)
    );
    assert_eq!(active(&state.0)[0].run_id, run);
    std::fs::remove_dir(temp).unwrap();
    let stop = std::time::Instant::now() + Duration::from_secs(8);
    while !attempts
        .recv_timeout(stop.saturating_duration_since(std::time::Instant::now()))
        .unwrap()
    {}
    assert!(active(&state.0).is_empty());
}
