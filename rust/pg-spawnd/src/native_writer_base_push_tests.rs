use super::*;

/// The owning host reclaims its admitted cache before pushing the recorded head.
#[test]
fn host_push_reclaims_cargo_after_the_other_build_releases_its_lease() {
    const FIXTURE: &str = "PG_NATIVE_PUSH_CARGO_FIXTURE";
    let Some(root) = std::env::var_os(FIXTURE) else {
        let root = tempfile::tempdir().unwrap();
        let reader = root.path().join("process-reader");
        pg_worker_core::executable_test_support::write_private_executable(
            &reader,
            "#!/bin/sh\nprintf '%s\\n' '[[],false]'\n",
        );
        let mut child = Command::new(std::env::current_exe().unwrap());
        pg_worker_core::git_test_support::configure(&mut child, root.path());
        let result = child
            .args(["--exact", std::thread::current().name().unwrap()])
            .env(FIXTURE, root.path())
            .env("PLANGRAPH_CARGO_TARGET_CAP_GB", "0.0000005")
            .env("PG_PROCESS_INVENTORY", "reader")
            .env("PG_PROCESS_CWD_READER", reader)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&result.stdout);
        assert!(
            result.status.success() && stdout.contains("1 passed; 0 failed"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
        return;
    };
    let dir = tempfile::tempdir_in(root).unwrap();
    let mut host = local_base_fixture(dir.path());
    pg_worker_core::executable_test_support::write_private_executable(
        dir.path().join("codex"),
        "#!/bin/sh\nexit 99\n",
    );
    host.tool_path = std::env::join_paths(
        std::iter::once(dir.path().to_path_buf()).chain(std::env::split_paths(&host.tool_path)),
    )
    .unwrap()
    .into_string()
    .unwrap();
    host.run_id = "run-localbase".into();
    let head = host.prepare().unwrap();
    let target = dir.path().join("cargo-target");
    host.record_path = dir
        .path()
        .join("runs")
        .join(&host.run_id)
        .join("record.json");
    fs::create_dir_all(host.record_path.parent().unwrap()).unwrap();
    let artifact = target.join("debug/artifact");
    fs::create_dir_all(artifact.parent().unwrap()).unwrap();
    fs::write(target.join("debug/.cargo-lock"), []).unwrap();
    let pin = Placement::legacy(target.clone());
    fs::write(&artifact, b"active build output").unwrap();
    host.cargo_slot(&pin).unwrap();
    assert!(
        pg_worker_core::cargo_cache::try_exclusive_lease(&target)
            .unwrap()
            .is_some(),
        "the idle writer does not hold the shared target lease"
    );
    let build = pg_worker_core::cargo_cache::try_shared_lease(&target)
        .unwrap()
        .unwrap();
    pg_worker_core::disk_runtime::pre_push_cargo(&host.cwd, &pin).unwrap();
    assert_eq!(fs::read(&artifact).unwrap(), b"active build output");
    drop(build);

    fs::write(&artifact, [0; 1024]).unwrap();
    let record = json!({
        "run_id": host.run_id, "status": "failed", "exit_code": 7, "base_sha": head,
        "cargo_build": pin, "final_head": head, "push_pending": head,
        "review": {"head": head, "verdict": "ACCEPT"}
    });
    fs::write(&host.record_path, record.to_string()).unwrap();
    host.fast_checks(&head).unwrap();
    assert!(host.stamped(&head));
    let retry = |host: &mut Host, mut record: Value| {
        let attempt = record["resume_number"].as_u64().unwrap_or_default();
        record["resume_number"] = json!(attempt + 1);
        record["status"] = json!("running");
        native_writer::clear_ended(&mut record, native_writer::RESUME_REOPEN_FIELDS);
        host.save(&record).unwrap();
        let result = native_writer::run_resume(host, record, "fixture-session", "retry push");
        let saved = commands::read_record(&host.record_path).unwrap();
        assert!(saved["ledger_error"].is_null(), "{saved}");
        result
    };

    assert!(host
        .push(&head)
        .unwrap_err()
        .contains("not an identified Cargo target"));
    assert!(artifact.exists());
    fs::write(
        target.join("CACHEDIR.TAG"),
        "Signature: 8a477f597d28d172789f06886806bc55",
    )
    .unwrap();

    let git_dir = target.join(".git");
    git_in(&target, &["init", "-q"]);
    let deferred = retry(&mut host, record);
    assert_eq!(deferred["push_pending"], head);
    assert!(deferred["push_failures"][0]["output"]
        .as_str()
        .unwrap()
        .contains("contains .git"));
    assert!(git_dir.join("HEAD").is_file());
    assert!(artifact.exists());
    fs::rename(git_dir, dir.path().join("preserved-git")).unwrap();

    let build = pg_worker_core::cargo_cache::try_shared_lease(&target)
        .unwrap()
        .unwrap();
    let writer_target = host.cargo_slot(&pin).unwrap().path.clone();
    let deferred = retry(&mut host, deferred);
    assert_eq!(deferred["push_pending"], head);
    assert!(deferred["push_failures"][1]["output"]
        .as_str()
        .unwrap()
        .contains("cache lease held"));
    assert!(artifact.exists());
    assert!(writer_target.is_dir());
    assert!(
        pg_worker_core::cargo_cache::try_exclusive_lease(&writer_target)
            .unwrap()
            .is_some(),
        "host preflight starts after handing off the writer lease"
    );
    let origin = dir.path().join("origin.git");
    let pushed_ref = "refs/heads/phase/local-result";
    assert!(!Command::new("git")
        .arg("-C")
        .arg(&origin)
        .args(["show-ref", "--verify", "--quiet", pushed_ref])
        .status()
        .unwrap()
        .success());
    drop(build);

    let done = retry(&mut host, deferred);
    assert_eq!(done["status"], "completed", "{done}");
    assert_eq!(done["pushed"], pushed_ref);
    let saved = commands::read_record(&host.record_path).unwrap();
    assert_eq!(saved["pushed"], pushed_ref);
    assert!(saved["push_pending"].is_null());
    assert!(!artifact.exists());
    assert_eq!(git_in(&origin, &["rev-parse", pushed_ref]), head);
}
