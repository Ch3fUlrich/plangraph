//! The daemon binds a durable slot before each launcher call and frees a proven pre-exec bind.
use super::{
    finalize,
    group::*,
    record::{RunRecord, Status},
    slot_bind::*,
    supervise::*,
    supervisor::*,
};
use crate::{
    hosts::Role,
    slots::{self, ActiveSlot, GroupLiveness, GroupState, ProcessState, SlotClass, SlotTable},
};
use serde_json::json;
use std::{
    path::Path,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

const DAEMON: (u32, u64) = (4_000_001, 77);
const HOLD: &str = "i=0; while [ ! -e go ] && [ $i -lt 400 ]; do sleep .01; i=$((i+1)); done";

fn table(dir: &Path) -> SlotTable {
    slots::with_table(dir, Duration::from_secs(2), |t| t.clone()).unwrap()
}
fn bind_cfg(dir: &Path) -> SlotBindCfg {
    SlotBindCfg {
        slots_dir: dir.into(),
        daemon_pid: DAEMON.0,
        daemon_start_time: DAEMON.1,
        role: Role::Implement,
        class: SlotClass::Writer,
        repo_id: "repo".into(),
        reservation_mb: 512,
    }
}
/// A fake launcher: counts calls and notes whether the daemon's bound row was in the table at
/// the moment of each call, then starts the real (plain) process.
struct Counting {
    calls: AtomicUsize,
    bound_at_call: Mutex<Vec<bool>>,
    /// Whether the run record already carried the launch marker at each call.
    marked_at_call: Mutex<Vec<bool>>,
    /// The role of the bound row of each launched run, by unit.
    role_at_call: Mutex<Vec<(String, Role)>>,
    slots_dir: std::path::PathBuf,
}
impl Launcher for Counting {
    fn launch(
        &self,
        unit: &str,
        spec: &LaunchSpec<'_>,
        c: &Confinement,
        l: &RunLimits,
    ) -> Result<Grouped, LaunchError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let bound = table(&self.slots_dir).active.iter().any(|s| {
            s.bound && s.group.as_deref() == Some(unit) && (s.pid, s.start_time) == DAEMON
        });
        self.bound_at_call.lock().unwrap().push(bound);
        if let Some(row) = table(&self.slots_dir)
            .active
            .iter()
            .find(|s| s.group.as_deref() == Some(unit))
        {
            self.role_at_call
                .lock()
                .unwrap()
                .push((unit.into(), row.role));
        }
        let run_id = unit.strip_prefix("pg-").unwrap();
        let marked = RunRecord::read(&self.slots_dir, run_id)
            .unwrap()
            .get(LAUNCH_STARTED)
            .is_some_and(|v| !v.is_null());
        self.marked_at_call.lock().unwrap().push(marked);
        SystemLauncher.launch(unit, spec, c, l)
    }
}
fn supervisor(dir: &Path, max_runs: usize) -> (Supervisor, Arc<Counting>) {
    let mut cfg = SupervisorCfg::new(Config {
        state_dir: dir.into(),
        confinement: Confinement::Plain,
        grace: Duration::from_millis(30),
        kill_timeout: Duration::from_millis(50),
        reader_grace: Duration::from_millis(50),
        held_poll: Duration::from_millis(10),
        ..Default::default()
    });
    cfg.max_runs = max_runs;
    cfg.slot_bind = Some(bind_cfg(dir));
    let launcher = Arc::new(Counting {
        calls: AtomicUsize::new(0),
        bound_at_call: Mutex::new(Vec::new()),
        marked_at_call: Mutex::new(Vec::new()),
        role_at_call: Mutex::new(Vec::new()),
        slots_dir: dir.into(),
    });
    (
        Supervisor::with_launcher(cfg, launcher.clone()).unwrap(),
        launcher,
    )
}
fn spec(dir: &Path, n: usize, script: &str) -> RunSpec {
    RunSpec {
        run_id: format!("run-{n}"),
        job_id: "job-test".into(),
        program: "sh".into(),
        args: vec!["-c".into(), script.into()],
        cwd: dir.into(),
        env: vec![],
        stdin: None,
        base: Default::default(),
        events: vec![],
        finish: None,
        allow_shas: Default::default(),
    }
}
fn until(mut f: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(8);
    while !f() {
        assert!(Instant::now() < deadline, "deadline exceeded");
        thread::sleep(Duration::from_millis(10));
    }
}
fn status(dir: &Path, n: usize) -> String {
    RunRecord::read(dir, &format!("run-{n}"))
        .unwrap()
        .to_value()["status"]
        .as_str()
        .unwrap()
        .into()
}

#[test]
fn a_pending_request_is_durable_and_makes_no_launcher_call() {
    let d = tempfile::tempdir().unwrap();
    let (s, launcher) = supervisor(d.path(), 1);
    s.start(spec(d.path(), 0, HOLD)).unwrap();
    until(|| status(d.path(), 0) == "running");
    s.start(spec(d.path(), 1, "true")).unwrap();
    until(|| table(d.path()).queued.iter().any(|t| t.run_id == "run-1"));
    let t = table(d.path());
    let ticket = t.queued.iter().find(|t| t.run_id == "run-1").unwrap();
    assert_eq!((ticket.pid, ticket.start_time), DAEMON);
    assert!(t.active.iter().all(|a| a.run_id != "run-1"));
    // The queued run was not launched: only run-0 reached the launcher.
    assert_eq!(launcher.calls.load(Ordering::SeqCst), 1);
    assert_eq!(status(d.path(), 1), "queued");
    std::fs::write(d.path().join("go"), "").unwrap();
    until(|| status(d.path(), 1) == "completed" || status(d.path(), 1) == "failed");
    assert_eq!(launcher.calls.load(Ordering::SeqCst), 2);
}

#[test]
fn a_refused_bind_makes_no_launcher_call() {
    let d = tempfile::tempdir().unwrap();
    // Another owner already holds a slot of this run id.
    slots::with_table(d.path(), Duration::from_secs(2), |t| {
        t.active.push(ActiveSlot {
            run_id: "run-3".into(),
            pid: 99,
            start_time: 5,
            role: Role::Implement,
            class: SlotClass::Writer,
            repo_id: "other".into(),
            seat_slot: None,
            group: None,
            reservation_mb: 1,
            created_ms: 1,
            bound: false,
        })
    })
    .unwrap();
    let (s, launcher) = supervisor(d.path(), 2);
    // The refusal comes back from `start` itself, before any record is written, with no
    // launcher call.
    assert!(matches!(
        s.start(spec(d.path(), 3, "true")),
        Err(SupervisorError::Start(StartError::Admission(_)))
    ));
    assert_eq!(launcher.calls.load(Ordering::SeqCst), 0);
    assert!(RunRecord::read(d.path(), "run-3").is_err());
    assert!(!d.path().join("runs/run-3/claim").exists());
    // The other owner's row is untouched and no ticket of ours is left behind.
    let t = table(d.path());
    assert_eq!(t.active.len(), 1);
    assert_eq!(t.active[0].pid, 99);
    assert!(t.queued.is_empty());
    // The refused run freed its local place: the next run is admitted.
    s.start(spec(d.path(), 4, "true")).unwrap();
    until(|| status(d.path(), 4) == "completed");
    assert_eq!(launcher.calls.load(Ordering::SeqCst), 1);
}

#[test]
fn a_bound_run_launches_once_with_its_reservation_and_frees_it_at_the_end() {
    let d = tempfile::tempdir().unwrap();
    let (s, launcher) = supervisor(d.path(), 2);
    s.start(spec(d.path(), 0, HOLD)).unwrap();
    until(|| status(d.path(), 0) == "running");
    let pid = RunRecord::read(d.path(), "run-0").unwrap().to_value()["pid"]
        .as_u64()
        .unwrap();
    // Once launched, the row is keyed by the run's own process, not the daemon.
    until(|| {
        table(d.path())
            .active
            .iter()
            .any(|a| u64::from(a.pid) == pid)
    });
    let t = table(d.path());
    let row = t.active.iter().find(|a| a.run_id == "run-0").unwrap();
    assert!(row.bound);
    assert_eq!(
        row.group, None,
        "plain launch must discard the pre-exec placeholder"
    );
    assert_eq!(row.reservation_mb, 512);
    assert_ne!(row.pid, DAEMON.0);
    assert!(t.queued.is_empty());
    std::fs::write(d.path().join("go"), "").unwrap();
    until(|| status(d.path(), 0) == "completed");
    until(|| table(d.path()).active.is_empty());
    assert_eq!(launcher.calls.load(Ordering::SeqCst), 1);
    assert_eq!(*launcher.bound_at_call.lock().unwrap(), [true]);
    // The launch marker was durable before the launcher ran.
    assert_eq!(*launcher.marked_at_call.lock().unwrap(), [true]);
}

/// A launcher that reports the cgroup scope path a confined launch would enter, while the
/// process itself stays plain so the test host needs no cgroup manager.
struct Scoped {
    scope: String,
}
impl Launcher for Scoped {
    fn launch(
        &self,
        unit: &str,
        spec: &LaunchSpec<'_>,
        c: &Confinement,
        l: &RunLimits,
    ) -> Result<Grouped, LaunchError> {
        let grouped = SystemLauncher.launch(unit, spec, c, l)?;
        let identity = grouped.group.identity();
        let (pid, start_time) = (identity.pid, identity.start_time);
        Ok(Grouped {
            child: grouped.child,
            group: Box::new(ScopedGroup {
                inner: grouped.group,
                identity: Identity {
                    pid,
                    start_time,
                    group: Some(self.scope.clone()),
                },
            }),
        })
    }
}
struct ScopedGroup {
    inner: Box<dyn RunGroup>,
    identity: Identity,
}
impl RunGroup for ScopedGroup {
    fn identity(&self) -> &Identity {
        &self.identity
    }
    fn members(&self) -> std::io::Result<Vec<u32>> {
        self.inner.members()
    }
    fn terminate(&self) {
        self.inner.terminate();
    }
    fn kill(&self) {
        self.inner.kill();
    }
}
struct DeadOwner;
impl GroupLiveness for DeadOwner {
    fn group_state(&self, _: &str) -> GroupState {
        GroupState::Unknown
    }
    fn process_alive(&self, _: u32, _: u64) -> bool {
        false
    }
    fn process_state(&self, _: u32, _: u64) -> ProcessState {
        ProcessState::Dead
    }
}
struct NoScope;
impl StartProof for NoScope {
    fn scope_started(&self, _: &str) -> Started {
        Started::No
    }
}

#[test]
fn a_scoped_launch_rekeys_the_row_to_the_scope_and_keeps_it_after_a_pre_exec_sweep() {
    let d = tempfile::tempdir().unwrap();
    let scope = "/sys/fs/cgroup/agent-runs.slice/pg-run-0.scope";
    let mut cfg = SupervisorCfg::new(Config {
        state_dir: d.path().into(),
        confinement: Confinement::Plain,
        grace: Duration::from_millis(30),
        kill_timeout: Duration::from_millis(50),
        reader_grace: Duration::from_millis(50),
        held_poll: Duration::from_millis(10),
        ..Default::default()
    });
    cfg.max_runs = 1;
    cfg.slot_bind = Some(bind_cfg(d.path()));
    let s = Supervisor::with_launcher(
        cfg,
        Arc::new(Scoped {
            scope: scope.into(),
        }),
    )
    .unwrap();
    s.start(spec(d.path(), 0, HOLD)).unwrap();
    until(|| status(d.path(), 0) == "running");
    until(|| {
        table(d.path())
            .active
            .iter()
            .any(|row| row.run_id == "run-0" && row.group.as_deref() == Some(scope))
    });
    let row = table(d.path())
        .active
        .into_iter()
        .find(|row| row.run_id == "run-0")
        .unwrap();
    assert_eq!(row.group.as_deref(), Some(scope));
    // The rekeyed row names the scope, so it is no longer a pre-exec placeholder even when a
    // dead-owner sweep would otherwise consider the row.
    assert!(release_pre_exec(d.path(), &DeadOwner, &NoScope)
        .unwrap()
        .is_empty());
    assert!(table(d.path())
        .active
        .iter()
        .any(|row| row.run_id == "run-0" && row.group.as_deref() == Some(scope)));
    std::fs::write(d.path().join("go"), "").unwrap();
    until(|| status(d.path(), 0) == "completed");
}

#[test]
fn an_acknowledged_start_already_has_its_durable_ticket() {
    let d = tempfile::tempdir().unwrap();
    let (s, _launcher) = supervisor(d.path(), 1);
    s.start(spec(d.path(), 0, HOLD)).unwrap();
    until(|| status(d.path(), 0) == "running");
    s.start(spec(d.path(), 1, "true")).unwrap();
    // No waiting: the ticket was written before `start` returned.
    assert!(table(d.path()).queued.iter().any(|t| t.run_id == "run-1"));
    std::fs::write(d.path().join("go"), "").unwrap();
    until(|| status(d.path(), 1) == "completed");
}

/// The queued record exists before the ticket is written, and the ticket before the monitor.
struct Order {
    dir: std::path::PathBuf,
    record_existed: Mutex<Option<bool>>,
}
impl Admission for Order {
    fn enqueued(
        &self,
        run_id: &str,
        _: &serde_json::Map<String, serde_json::Value>,
    ) -> Result<(), BindError> {
        *self.record_existed.lock().unwrap() = Some(RunRecord::read(&self.dir, run_id).is_ok());
        Ok(())
    }
    fn acquire(&self, _: &str, _: &std::sync::atomic::AtomicBool) -> Admit {
        // The monitor runs only after `enqueued` returned.
        assert!(self.record_existed.lock().unwrap().is_some());
        Admit::Cancelled
    }
}
#[test]
fn the_queued_record_is_durable_before_the_ticket_and_the_ticket_before_the_monitor() {
    let d = tempfile::tempdir().unwrap();
    let order = Arc::new(Order {
        dir: d.path().into(),
        record_existed: Mutex::new(None),
    });
    let cfg = Config {
        state_dir: d.path().into(),
        confinement: Confinement::Plain,
        ..Default::default()
    };
    let rt = Runtime::with(cfg, order.clone(), Arc::new(SystemLauncher));
    super::supervise::start(&rt, spec(d.path(), 7, "true"))
        .unwrap()
        .join()
        .unwrap();
    assert_eq!(*order.record_existed.lock().unwrap(), Some(true));
}

#[test]
fn the_ticket_and_the_reservation_carry_the_role_of_the_run() {
    let d = tempfile::tempdir().unwrap();
    let (s, launcher) = supervisor(d.path(), 1);
    s.start(spec(d.path(), 0, HOLD)).unwrap();
    until(|| status(d.path(), 0) == "running");
    let mut review = spec(d.path(), 1, "true");
    review.base.insert("role".into(), json!("review"));
    s.start(review).unwrap();
    let t = table(d.path());
    assert_eq!(
        t.queued.iter().find(|t| t.run_id == "run-1").unwrap().role,
        Role::Review
    );
    assert_eq!(
        t.active.iter().find(|a| a.run_id == "run-0").unwrap().role,
        Role::Implement
    );
    std::fs::write(d.path().join("go"), "").unwrap();
    until(|| status(d.path(), 1) == "completed");
    // The promoted review run held a bound row under its own role at its launcher call.
    assert_eq!(
        *launcher.role_at_call.lock().unwrap(),
        [
            ("pg-run-0".to_owned(), Role::Implement),
            ("pg-run-1".to_owned(), Role::Review)
        ]
    );
}

#[test]
fn a_cancelled_pending_run_leaves_no_ticket() {
    let d = tempfile::tempdir().unwrap();
    let (s, launcher) = supervisor(d.path(), 1);
    s.start(spec(d.path(), 0, HOLD)).unwrap();
    until(|| status(d.path(), 0) == "running");
    s.start(spec(d.path(), 1, "true")).unwrap();
    until(|| !table(d.path()).queued.is_empty());
    s.cancel("run-1");
    until(|| table(d.path()).queued.is_empty());
    std::fs::write(d.path().join("go"), "").unwrap();
    until(|| status(d.path(), 0) == "completed");
    assert_eq!(launcher.calls.load(Ordering::SeqCst), 1);
}

mod acceptance;
mod recovery;

#[test]
fn a_failed_ticket_withdrawal_is_retried_after_a_failed_table_save() {
    let state = tempfile::tempdir().unwrap();
    let bind = SlotBind::new(bind_cfg(state.path()));
    bind.pending("run-stale", None).unwrap();
    let blocked_temp = state.path().join("slots.json.tmp");
    std::fs::create_dir(&blocked_temp).unwrap();
    std::fs::write(blocked_temp.join("block"), "").unwrap();
    assert!(bind.reserve("run-stale").is_err());
    bind.withdraw("run-stale");
    assert!(bind.pending("run-next", None).is_err());
    std::fs::remove_dir_all(blocked_temp).unwrap();
    bind.pending("run-next", None).unwrap();
    let tickets = table(state.path()).queued;
    assert_eq!(
        tickets
            .iter()
            .map(|ticket| ticket.run_id.as_str())
            .collect::<Vec<_>>(),
        ["run-next"]
    );
}
