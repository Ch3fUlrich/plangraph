use super::*;
use pg_worker_core::{
    hosts::Role,
    run::{slot_bind::SlotBindCfg, supervise::Config, supervisor::SupervisorCfg},
    slots::SlotClass,
};

/// The live launch adapter and the saved review share caller, source, and head writers.
#[cfg(unix)]
#[test]
fn review_record_carries_every_writer_used_by_the_launch_adapter() {
    use pg_worker_core::{
        executable_test_support::write_private_executable, git_test_support::command,
    };
    let state = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let out = command(repo.path()).args(args).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "-q"]);
    git(&["commit", "--allow-empty", "-qm", "base"]);
    let base = git(&["rev-parse", "HEAD"]);
    git(&[
        "commit",
        "--allow-empty",
        "-qm",
        "head\n\nWriter: gpt-6.2-sol",
    ]);
    let head = git(&["rev-parse", "HEAD"]);
    git(&["branch", "review-fixture", &head]);
    let source = state.path().join("runs/run-source");
    std::fs::create_dir_all(&source).unwrap();
    let adapter = state.path().join("launch");
    let wire = state.path().join("request.json");
    let response = json!({"argv":["/bin/true"],"cwd":repo.path(),"env":{},"stdin":"fixture",
        "prompt":"fixture","warnings":null,"events":null});
    write_private_executable(
        &adapter,
        format!(
            "#!/bin/sh\n/bin/cat > '{}'\nprintf '%s\\n' '{}'\n",
            wire.display(),
            response
        ),
    );
    let launch = crate::launch::LaunchAdapter::from_lookup(&|key| {
        (key == "PG_SPAWND_LAUNCH_CMD").then(|| adapter.clone().into_os_string())
    });
    let supervisor = Supervisor::new(SupervisorCfg::new(Config {
        state_dir: state.path().into(),
        confinement: pg_worker_core::run::group::Confinement::Plain,
        ..Config::default()
    }))
    .unwrap();
    let runs = Runs::new(Arc::new(supervisor));
    for (supplied, reviewed) in [
        (
            json!(["gemini"]),
            json!({"run_id":"run-source","writer_family":"anthropic"}),
        ),
        (
            json!([]),
            json!({"run_id":"run-source","given_writer_families":["anthropic","gemini"]}),
        ),
    ] {
        std::fs::write(source.join("record.json"), reviewed.to_string()).unwrap();
        let args = json!({"role":"review","prompt":"fixture","review_of":"run-source",
            "writer_families":supplied, "card":{"diff_ref":{"repo":repo.path(),"base":base,"head":"review-fixture"}}});
        let run = runs
            .spawn_using(
                state.path(),
                args.as_object().unwrap(),
                "fixture",
                json!("review"),
                json!({"first_leg":{"id":"fixture","harness":"fixture","family":"fixture"}}),
                |state, request| launch.request_for_launch(state, request, Duration::from_secs(5)),
            )
            .unwrap_or_else(|error| panic!("{}", error.into_error_data().message));
        let record = crate::records::read_record(state.path(), &run["run_id"])
            .unwrap_or_else(|error| panic!("{}", error.into_error_data().message));
        let sent: Value = serde_json::from_slice(&std::fs::read(&wire).unwrap()).unwrap();
        assert_eq!(sent["card"]["diff_ref"]["head"], head);
        assert!(sent["review_of"].is_null());
        assert_eq!(record["given_writer_families"], sent["writer_families"]);
        assert_eq!(
            sent["writer_families"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(Value::as_str)
                .collect::<BTreeSet<_>>(),
            BTreeSet::from(["anthropic", "gemini", "gpt-6.2-sol"])
        );
    }
}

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

/// A spawned review carries every family excluded by its reviewed run.
#[test]
fn prepared_review_preserves_review_of_writer_families() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path();
    let runs = Runs::new(Arc::new(
        Supervisor::new(SupervisorCfg::new(Config {
            state_dir: state.into(),
            ..Config::default()
        }))
        .unwrap(),
    ));
    let git = |args: &[&str]| {
        let output = pg_worker_core::git_test_support::command(state)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "-q", "--object-format=sha256"]);
    let message = "Review fixture\n\nWriter: deepseek";
    git(&["commit", "--allow-empty", "-qm", message]);
    for (source, inherited) in [
        (
            json!({"given_writer_families":["claude","subq"],"writer_family":"reviewer"}),
            json!(["subq", "claude", "deepseek"]),
        ),
        (
            json!({"given_writer_families":[],"writer_family":"gemini"}),
            json!(["subq", "gemini", "deepseek"]),
        ),
    ] {
        let source_id = new_run_id();
        RunRecord::create(
            state,
            &source_id,
            "fixture",
            source.as_object().unwrap().clone(),
            Status::Completed,
            1.0,
        )
        .unwrap();
        let mut args = json!({
            "role":"review","card":{"title":"Fixture","diff_ref":{"repo": state, "head":"HEAD"}},
            "review_of":source_id,"writer_families":["subq"]
        });
        args["writer_families"] = crate::launch::review_writers(state, args.as_object().unwrap())
            .unwrap_or_else(|error| panic!("{}", error.into_error_data().message));
        let leg = json!({"id":"fixture","family":"gpt","harness":"fixture"});
        let run = new_run_id();
        runs.start_prepared(
            state,
            args.as_object().unwrap(),
            "fixture",
            &json!("review"),
            &json!({"first_leg":leg,"legs":[leg]}),
            &leg,
            &run,
            "job-fixture",
            crate::launch::LaunchSpec {
                argv: vec!["fixture".into()],
                cwd: state.into(),
                env: BTreeMap::new(),
                stdin: Some("Review the fixture.".into()),
                prompt: Some("Review the fixture.".into()),
                warnings: None,
                events: None,
                max_request_tokens: None,
                split_inline_diff: false,
            },
            None,
            &json!({}),
            true,
            None,
        )
        .unwrap_or_else(|error| panic!("{}", error.into_error_data().message));
        let record = RunRecord::read(state, &run).unwrap().to_value();
        assert_eq!(record["given_writer_families"], inherited, "{record}");
    }
}
