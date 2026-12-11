use super::*;

#[cfg(unix)]
#[test]
fn completed_scrub_hit_head_becomes_failed_head_gate_rejected_with_diagnostic() {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().join("work");
    let state = root.path().join("state");
    fs::create_dir(&cwd).unwrap();
    let git = |args: &[&str]| {
        let out = pg_worker_core::git_test_support::command(&cwd)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "-q"]);
    git(&["commit", "--allow-empty", "-qm", "base"]);
    let base = git(&["rev-parse", "HEAD"]);
    let words = root.path().join("words");
    let vocabulary = "fixture_scrub_vocabulary_qxz\n";
    fs::write(&words, vocabulary).unwrap();
    fs::write(cwd.join("notes.txt"), vocabulary).unwrap();
    git(&["add", "notes.txt"]);
    git(&["commit", "-qm", "fixture\n\nPlan-Item: demo:FIXTURE"]);
    let head = git(&["rev-parse", "HEAD"]);
    fs::create_dir(cwd.join("tools")).unwrap();
    std::os::unix::fs::symlink(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/preflight_private_scrub.py"),
        cwd.join("tools/preflight_private_scrub.py"),
    )
    .unwrap();

    let mut registered = Registered::start(
        state.clone(),
        json!({
            "run_kind":"fleet-session", "fleet_session_name":"writer-fixture",
            "session_id":"fixture", "cwd":cwd, "admitted_base":base, "item_keys":["demo:FIXTURE"],
            "role":"implement","host":"fixture","harness":"claude",
        }),
    )
    .unwrap();
    registered.save("head", json!(head)).unwrap();
    let check = |gate: &crate::head_gate::Gate<'_>| {
        crate::head_gate::run(&crate::head_gate::Gate {
            words: Some(&words),
            ..*gate
        })
    };
    let peers = || {
        Ok(vec![
            json!({"kind":"background","sessionId":"fixture","state":"done"}),
        ])
    };
    recover_with(&state, peers, check).unwrap();
    let record: Value = serde_json::from_slice(&fs::read(&registered.path).unwrap()).unwrap();
    let witness: Value = serde_json::from_slice(
        &fs::read(
            state
                .join(FLEET_OUTCOMES)
                .join(format!("{}.json", registered.id())),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(record, witness);
    assert_eq!(record["status"], "failed");
    assert_eq!(record["reason"], "head_gate_rejected");
    assert_eq!(record["head_gate"]["head"], head);
    let message = record["head_gate"]["diagnostic"].as_str().unwrap();
    assert!(message.contains("notes.txt"), "{message}");
    let native_error = check(&crate::head_gate::Gate {
        cwd: &cwd,
        base: &base,
        head: &head,
        keys: &["demo:FIXTURE".into()],
        words: None,
    })
    .unwrap_err();
    assert_eq!(
        record["head_gate"],
        crate::head_gate::diagnostic(&base, &head, false, &native_error)
    );
}
