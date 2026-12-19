use super::*;
use pg_worker_core::batch_steps::{
    ResultOf, ReviewRouteCause, ReviewRouteKind, ReviewRouteStage, Stage, Step, StepAttempt,
};

/// The live host revalidates its saved interpreter after the initial admission.
#[test]
fn live_review_rejects_changed_interpreter() {
    const FIXTURE: &str = "PG_INTERPRETER_REPLAY_FIXTURE";
    let Some(root) = std::env::var_os(FIXTURE) else {
        let root = tempfile::tempdir().unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap());
        pg_worker_core::git_test_support::configure(&mut child, root.path());
        let output = child
            .args(["--exact", std::thread::current().name().unwrap()])
            .env(FIXTURE, root.path())
            .env_remove("PG_SPAWND_PYTHON")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success() && stdout.contains("1 passed; 0 failed"), "{stdout}");
        return;
    };
    let root = Path::new(&root);
    let run = root.join("runs/run-fixture");
    let host = ledger_host(root, &run);
    let interpreter = root.join("venv/bin/python");
    fs::create_dir_all(interpreter.parent().unwrap()).unwrap();
    fs::write(root.join("venv/pyvenv.cfg"), "").unwrap();
    write_private_executable(&interpreter, "#!/bin/sh\nexit 0\n");
    let pin = pg_worker_core::writer_families::ReviewPython::admit(
        interpreter.clone(),
        root.into(),
        vec![],
        true,
    )
    .unwrap();
    let record = json!({"review_python":pin});
    assert!(host.review_python(&record).is_err());
    crate::native_writer_host::interpreter::save_override(root, "run-fixture", &pin).unwrap();
    assert!(host.review_python(&record).unwrap().is_some());
    let other = interpreter.with_file_name("other-python");
    write_private_executable(&other, "#!/bin/sh\nexit 0\n");
    let other = pg_worker_core::writer_families::ReviewPython::admit(
        other, root.into(), vec![], true,
    )
    .unwrap();
    assert!(host.review_python(&json!({"review_python":other})).is_err());
    write_private_executable(&interpreter, "#!/bin/sh\nexit 99\n");
    let Err(reason) = host.review_python(&record) else {
        panic!("changed pin was accepted");
    };
    assert!(
        reason.starts_with("review_interpreter_unavailable"),
        "{reason}"
    );
}

/// Save, recover, and replay a deferral through the native batch's own actions.
#[test]
fn native_review_deferral_is_bound_to_the_saved_review_intent() {
    let (root, run, tools) = fixture();
    let repo = root.path().join("repo");
    let head = git(&repo, &["rev-parse", "HEAD"]);
    let args = args(
        &run,
        &repo,
        &run.join("brief"),
        &tools.join("provider"),
        &head,
    );
    let bind = |record| {
        Actions::new(
            host(root.path(), &run, &repo, &tools),
            record,
            services(root.path(), &run, &tools, &head),
            &args,
            "lane/fixture".into(),
        )
    };
    let initial = json!({
        "run_id":"run-fixture", "run_kind":"native-codex", "host":"fixture",
        "status":"running", "session_id":SESSION, "review_base":{"head":head,"base":head},
        "review":{"head":head,"verdict":"ACCEPT"}, "push_pending":{"head":head},
        "batch_review_receipts":{"run-old":{"head":"old","verdict":"ACCEPT"}},
    });
    let mut actions = bind(initial);
    let claim = actions.claim(&args.items).unwrap();
    let stamp = pg_worker_core::worktree::fast_check_stamp(&repo, &head).unwrap();
    let local_stamp = actions.host.stamp(&head).unwrap();
    let green = pg_worker_core::fast_check_stamp::render(
        &head,
        &[pg_worker_core::fast_check_stamp::Check {
            label: "fixture".into(),
            rc: 0,
            seconds: 0.0,
        }],
    );
    for path in [&stamp, &local_stamp] {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, &green).unwrap();
    }
    let stamp_name = stamp.to_str().unwrap();
    let cause = ReviewRouteCause::new(
        ReviewRouteKind::Policy,
        ReviewRouteStage::SplitDispatch,
        "required_review_family_unavailable",
    );
    let outcome = actions
        .record_review_outcome(
            json!({"head":head,"status":native_writer::REVIEW_DEFERRED,"cause":cause}),
            &head,
            stamp_name,
            4,
            1,
        )
        .unwrap();
    assert!(matches!(outcome, ReviewOutcome::Deferred(_)));
    let saved = commands::read_record(&run.join("record.json")).unwrap();
    assert_eq!(saved["batch_deferred_review"]["cause"], json!(cause));
    assert_eq!(saved["batch_review_receipts"]["run-old"]["head"], "old");
    assert!(saved["review"].is_null());
    assert!(saved["push_pending"].is_null());
    let mut steps = BatchSteps {
        version: 1,
        repo: "demo/repo".into(),
        batch_key: "fixture".into(),
        rows: vec![StepAttempt {
            step: Step::Claim {
                items: args.items.clone(),
                result: ResultOf::Completed { output: claim },
            },
            stage: Stage {
                step_index: 0,
                attempt: 1,
                started_at_ms: 0,
                ended_at_ms: 1,
            },
        }],
    };
    let mut resumed = bind(saved.clone());
    assert_eq!(
        resumed
            .recover_review_deferral(&steps, &head, stamp_name, 4, 1)
            .unwrap(),
        Some(cause.clone())
    );
    assert!(resumed
        .recover_review_deferral(&steps, &head, stamp_name, 4, 2)
        .unwrap()
        .is_none());
    for key in [
        "head", "stamp", "claim", "session", "basis", "cause", "run_id",
    ] {
        let mut altered = saved.clone();
        altered["batch_deferred_review"][key] = json!("another-binding");
        let error = bind(altered)
            .recover_review_deferral(&steps, &head, stamp_name, 4, 1)
            .unwrap_err();
        assert!(
            error.contains("differs from the bound review intent"),
            "{key}: {error}"
        );
    }
    let claim_path = run.join("batch-steps-claim.json");
    let held = fs::read(&claim_path).unwrap();
    let mut changed_claim: Value = serde_json::from_slice(&held).unwrap();
    changed_claim["grants"][0]["epoch"] = json!(8);
    fs::write(&claim_path, changed_claim.to_string()).unwrap();
    let error = resumed
        .recover_review_deferral(&steps, &head, stamp_name, 4, 1)
        .unwrap_err();
    assert!(error.contains("saved epoch receipt differs"), "{error}");
    fs::write(claim_path, held).unwrap();

    let tracked = repo.join("fixture.txt");
    let original = fs::read(&tracked).unwrap();
    fs::write(&tracked, "new work after the reviewed head").unwrap();
    let error = resumed
        .recover_review_deferral(&steps, &head, stamp_name, 4, 1)
        .unwrap_err();
    assert!(
        error.contains("differs from the clean batch head"),
        "{error}"
    );
    fs::write(tracked, original).unwrap();

    fs::remove_file(&stamp).unwrap();
    let error = resumed
        .recover_review_deferral(&steps, &head, stamp_name, 4, 1)
        .unwrap_err();
    assert!(
        error.contains("no matching green fast-check stamp"),
        "{error}"
    );
    fs::write(&stamp, green).unwrap();
    steps.rows.push(StepAttempt {
        step: Step::Review {
            head: head.clone(),
            stamp: stamp_name.into(),
            result: ResultOf::Completed { output: outcome },
        },
        stage: Stage {
            step_index: 4,
            attempt: 1,
            started_at_ms: 2,
            ended_at_ms: 3,
        },
    });
    resumed.record["review"] = json!({"head":head,"verdict":"ACCEPT"});
    resumed.record["push_pending"] = json!({"head":head});
    resumed.restore(&steps).unwrap();
    assert_eq!(resumed.record["review_deferred_head"], head);
    assert_eq!(resumed.record["review_cause"], json!(cause));
    assert!(resumed.record["review"].is_null());
    assert!(resumed.record["push_pending"].is_null());
}
