use super::*;
use pg_worker_core::run::record::new_run_id;

const HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

/// Pinned Claude review output must name a known dispatch SHA.
#[test]
fn alpha_regression_claude_uses_the_first_valid_pinned_head() {
    let temp = tempfile::tempdir().unwrap();
    let (mut record, leg) = seat(temp.path(), 1);
    record.set("head_sha", json!("invalid"));
    record.set("review_shadow_for", json!("run-other"));
    let answer = |head| format!("HEAD: {head}\nVERDICT: FAIL");
    let other = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    let args = json!({"card":{"diff_ref":{"head_sha":"invalid", "head":HEAD}}});
    let args = args.as_object().unwrap();
    stream(&mut record, &answer(other), "claude-sonnet-5-5");
    assert!(super::claude::missing_verdict(&record, args, &leg));
    stream(&mut record, &answer(HEAD), "claude-sonnet-5-5");
    assert!(!super::claude::missing_verdict(&record, args, &leg));
    assert!(super::claude::missing_verdict(&record, &Args::new(), &leg));
}

/// Set up an explicitly pinned review record before the supervisor finalizes it.
fn seat(state: &Path, attempt: usize) -> (RunRecord, Value) {
    let leg = json!({"id":"fixture-sonnet-high","harness":"claude",
        "model":"claude-sonnet-5-5-high","family":"anthropic"});
    let row = json!({"leg":leg, "status":"running"});
    let record = runs::create(
        state,
        &new_run_id(),
        "fixture",
        json!({
            "role":"review","spawn_pin":true,"head_sha":HEAD,"cwd":state,
            "attempts":vec![row; attempt],"exit_code":0
        }),
        Status::Running,
    )
    .ok()
    .unwrap();
    (record, leg)
}

/// Supply the final Claude protocol frames from the fixture.
fn stream(record: &mut RunRecord, answer: &str, model: &str) {
    let frames = format!(
        "{}\n{}\n",
        json!({"type":"system","subtype":"init","model":model}),
        json!({"type":"result","is_error":false,"result":answer}),
    );
    let log = record.path().with_file_name("live.log");
    std::fs::write(&log, &frames).unwrap();
    record.set("live_log", json!(log));
    record.set("stdout_tail", json!(frames));
}

/// A successful Claude process can finish without returning a review.
#[test]
fn pinned_claude_requires_a_head_and_verdict() {
    let repo = tempfile::tempdir().unwrap();
    for args in [
        &["init", "-q"][..],
        &["commit", "--allow-empty", "-qm", "fixture"],
    ] {
        assert!(pg_worker_core::git_test_support::command(repo.path())
            .args(args)
            .status()
            .unwrap()
            .success());
    }
    let head = crate::cli_review::git(repo.path(), &["rev-parse", "HEAD"])
        .ok()
        .unwrap();
    let complete = format!("HEAD: {head}\nVERDICT: FAIL");
    for (answer, expected) in [
        ("I will review the repository files.", Status::Failed),
        ("VERDICT: REQUEST_CHANGES", Status::Failed),
        (
            "HEAD: bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\nVERDICT: FAIL",
            Status::Failed,
        ),
        (complete.as_str(), Status::Running),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (mut record, leg) = seat(dir.path(), 2);
        record.set("head_sha", json!(head));
        record.set("cwd", json!(repo.path()));
        stream(&mut record, answer, "claude-sonnet-5-5");
        let hook = hook_with_group(Args::new(), leg, 2, None, BTreeSet::new(), None, None);
        assert!(hook.run(&mut record, Status::Completed).is_none());
        assert_eq!(record.status(), Some(expected), "{answer}");
        let saved = record.to_value();
        if expected == Status::Failed {
            assert_eq!(saved["reason"], "no_verdict");
            assert_eq!(saved["exit_code"], 6);
            assert_eq!(saved["attempts"][1]["status"], "failed");
        } else {
            assert_eq!(saved["attempts"][1]["status"], "completed");
            assert_eq!(saved["completion"]["head_sha"], head);
            assert_eq!(saved["verdict"], "fail");
        }
        assert_eq!(saved["served_model_mismatch"], true);
        assert_eq!(saved["attempts"][1]["served_model_mismatch"], true);
        let receipt = crate::mcp_receipts::mcp_run_text(saved, dir.path(), false);
        assert!(
            receipt.contains("\"served_model_mismatch\": true"),
            "{receipt}"
        );
    }
}

/// The same-leg relaunch records both attempts and exhausts its budget after one retry.
#[test]
fn pinned_claude_retries_an_incomplete_stream_once_on_the_same_leg() {
    /// Build a replacement launch without starting a provider.
    fn prepare_fixture(
        record: &RunRecord,
        _: &Args,
        leg: &Value,
        _: Option<(usize, usize, &[String])>,
    ) -> Result<Prepared, crate::errors::ToolError> {
        assert_eq!(leg["id"], "fixture-sonnet-high");
        Ok((
            new_job_id(),
            crate::launch::LaunchSpec {
                argv: vec!["claude".into()],
                cwd: state_of(record).into(),
                env: Default::default(),
                stdin: Some("review".into()),
                prompt: Some("review".into()),
                warnings: None,
                events: None,
                max_request_tokens: None,
                split_inline_diff: false,
            },
            None,
            None,
        ))
    }

    let dir = tempfile::tempdir().unwrap();
    let (mut record, leg) = seat(dir.path(), 1);
    stream(
        &mut record,
        "I will review the repository files.",
        "claude-sonnet-5-5",
    );
    let args = json!({"card":{},"leg":"fixture-sonnet-high","no_fallthrough":true});
    let hook = hook_with_preparer(
        args.as_object().unwrap().clone(),
        leg.clone(),
        1,
        None,
        BTreeSet::new(),
        None,
        None,
        prepare_fixture,
    );
    let retry = hook
        .run(&mut record, Status::Completed)
        .expect("same-leg retry");
    let saved = record.to_value();
    assert_eq!(saved["attempts"][0]["status"], "failed");
    assert_eq!(saved["attempts"][0]["skip_reason"], "no_verdict");
    assert_eq!(saved["attempts"][0]["served_model_mismatch"], true);
    assert_eq!(saved["attempts"][1]["leg"], leg);
    assert_eq!(retry.program, "claude");
    assert!(record.path().with_file_name("live-attempt-1.log").exists());

    stream(&mut record, "Still reading.", "claude-sonnet-5-5-high");
    record.set("exit_code", json!(0));
    let finish = retry.finish.unwrap();
    assert!(finish.run(&mut record, Status::Completed).is_none());
    let saved = record.to_value();
    assert_eq!(saved["status"], "failed");
    assert_eq!(saved["reason"], "no_verdict");
    assert_eq!(saved["exit_code"], 6);
    assert_eq!(saved["attempts"].as_array().unwrap().len(), 2);
    assert_ne!(saved["served_model_mismatch"], true);
}
