use super::*;
use crate::slots::{GroupLiveness, GroupState, ProcessState};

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
    // A queued record owned by the dead daemon makes the sweep do real work: it releases that
    // request, while the launched row keyed by its scope survives the sweep.
    let base = json!({SLOT_OWNER: {"pid": DAEMON.0, "start_time": DAEMON.1}})
        .as_object()
        .unwrap()
        .clone();
    RunRecord::create(
        d.path(),
        "run-1",
        "h",
        base,
        Status::Queued,
        finalize::now(),
    )
    .unwrap();
    slots::with_table(d.path(), Duration::from_secs(2), |t| {
        t.queued.push(slots::Ticket {
            run_id: "run-1".into(),
            pid: DAEMON.0,
            start_time: DAEMON.1,
            enqueued_ms: 1,
            role: Role::Implement,
            class: SlotClass::Writer,
            repo_id: "repo".into(),
            reservation_mb: 512,
        });
    })
    .unwrap();
    assert_eq!(
        release_pre_exec(d.path(), &DeadOwner, &NoScope).unwrap(),
        ["run-1"]
    );
    assert!(table(d.path()).queued.is_empty());
    assert!(table(d.path())
        .active
        .iter()
        .any(|row| row.run_id == "run-0" && row.group.as_deref() == Some(scope)));
    std::fs::write(d.path().join("go"), "").unwrap();
    until(|| status(d.path(), 0) == "completed");
}
