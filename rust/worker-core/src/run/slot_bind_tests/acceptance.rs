use super::*;

#[test]
fn a_reservation_refused_after_enqueue_leaves_no_ticket_and_no_launcher_call() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (supervisor, launcher) = supervisor(root, 1);
    supervisor.start(spec(root, 1, HOLD)).unwrap();
    until(|| status(root, 1) == "running");
    supervisor.start(spec(root, 2, "true")).unwrap();
    slots::with_table(root, Duration::from_secs(2), |table| {
        assert!(table.queued.iter().any(|ticket| ticket.run_id == "run-2"));
        table.active.push(ActiveSlot {
            run_id: "run-2".into(),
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
        });
    })
    .unwrap();
    std::fs::write(root.join("go"), "").unwrap();
    assert!(supervisor.wait_finished("run-2", Duration::from_secs(8)));
    let record = RunRecord::read(root, "run-2").unwrap();
    assert_eq!(record.status(), Some(Status::Failed));
    assert_eq!(record.get("reason"), Some(&json!("admission refused")));
    assert_eq!(launcher.calls.load(Ordering::SeqCst), 1);
    let table = table(root);
    assert!(table.queued.is_empty());
    assert!(table
        .active
        .iter()
        .any(|slot| slot.run_id == "run-2" && slot.pid == 99));
}

#[test]
fn a_failed_save_after_the_mutation_keeps_the_stale_id() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let bind = SlotBind::new(bind_cfg(root));
    bind.pending("run-stale", None).unwrap();
    let temp = root.join("slots.json.tmp");
    std::fs::create_dir(&temp).unwrap();
    std::fs::write(temp.join("keep"), "").unwrap();
    bind.withdraw("run-stale");
    assert_eq!(table(root).queued[0].run_id, "run-stale");
    assert!(bind.pending("run-next", None).is_err());
    std::fs::remove_dir_all(temp).unwrap();
    bind.pending("run-next", None).unwrap();
    let table = table(root);
    assert_eq!(table.queued.len(), 1);
    assert_eq!(table.queued[0].run_id, "run-next");
}
