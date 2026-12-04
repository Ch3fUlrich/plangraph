use super::*;
use pg_worker_core::{
    hosts::Role,
    run::{slot_bind::SlotBindCfg, supervise::Config, supervisor::SupervisorCfg},
    slots::SlotClass,
};

#[test]
fn prepared_start_reports_the_claim_cause_and_preserves_duplicate_text() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path();
    let mut cfg = SupervisorCfg::new(Config {
        state_dir: state.into(),
        ..Config::default()
    });
    cfg.slot_bind = Some(SlotBindCfg {
        slots_dir: state.into(),
        daemon_pid: 42,
        daemon_start_time: 12,
        role: Role::Implement,
        class: SlotClass::Writer,
        repo_id: "fixture".into(),
        reservation_mb: 0,
    });
    let runs = Runs::new(Arc::new(Supervisor::new(cfg).unwrap()));
    let start = |run_id| {
        runs.start_prepared(
            state,
            &Args::new(),
            "fixture",
            &json!("implement"),
            &Value::Null,
            &Value::Null,
            run_id,
            "job-fixture",
            crate::launch::LaunchSpec {
                argv: Vec::new(),
                cwd: state.into(),
                env: BTreeMap::new(),
                stdin: None,
                prompt: Some("must not be written".into()),
                warnings: None,
                events: None,
                max_request_tokens: None,
                split_inline_diff: false,
            },
            None,
            &json!({}),
            false,
            None,
        )
        .unwrap_err()
        .into_error_data()
        .message
    };
    let duplicate_run = new_run_id();
    let duplicate = state.join("runs").join(&duplicate_run);
    std::fs::create_dir_all(&duplicate).unwrap();
    std::fs::write(duplicate.join("claim"), "another owner").unwrap();
    assert_eq!(start(&duplicate_run), "run id already started or claimed");
    std::fs::create_dir(state.join("slots.json")).unwrap();
    let io_run = new_run_id();
    let message = start(&io_run);
    assert!(message.contains("slot table: io:"), "{message}");
    assert!(!state.join("runs").join(&io_run).join("prompt.txt").exists());
}
