use super::*;
use pg_worker_core::{
    hosts::Role,
    run::{group::unit_name, group_windows::creation_time, record::new_run_id},
    slots::{GroupLiveness, JobLiveness, ProcessState},
};

#[test]
fn windows_reclaim_releases_a_dead_owner_pre_exec_row_and_keeps_a_live_job() {
    let state = StateDir::new();
    let mut child = std::process::Command::new("cmd")
        .args(["/D", "/C", "exit"])
        .spawn()
        .unwrap();
    let pid = child.id();
    let started = creation_time(pid).unwrap();
    assert!(child.wait().unwrap().success());
    drop(child);
    assert_eq!(JobLiveness.process_state(pid, started), ProcessState::Dead);

    let abandoned = new_run_id();
    let started_job = new_run_id();
    let _job = crate::reconcile_scope_proof::fixture_job(&started_job);
    for run in [&abandoned, &started_job] {
        RunRecord::create(
            &state.0,
            run,
            "fixture",
            json!({"role":"implement", "slot_owner":{"pid":pid, "start_time":started}})
                .as_object()
                .unwrap()
                .clone(),
            Status::Queued,
            1.0,
        )
        .unwrap();
        slots::with_table(&state.0, Duration::from_secs(2), |table| {
            table.active.push(slots::ActiveSlot {
                run_id: run.clone(),
                pid,
                start_time: started,
                role: Role::Implement,
                class: slots::SlotClass::Writer,
                repo_id: "fixture".into(),
                seat_slot: None,
                group: Some(unit_name(run)),
                reservation_mb: 1,
                created_ms: 1000,
                bound: true,
            });
        })
        .unwrap();
    }
    bindings::reclaim_after(&state.0, &[]).unwrap();
    let rows = slots::with_table(&state.0, Duration::from_secs(2), |table| {
        table.active.clone()
    })
    .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].run_id, started_job);
}
