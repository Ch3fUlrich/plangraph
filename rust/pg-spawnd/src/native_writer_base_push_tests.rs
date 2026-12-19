use super::*;

/// Saving a rechecked run replaces the old intent and preserves the newly bound one.
#[test]
fn review_fix_host_preserves_only_current_publication_generation() {
    let directory = tempfile::tempdir().unwrap();
    let mut host = local_base_fixture(directory.path());
    host.run_id = "run-localbase".into();
    host.record_path = directory.path().join("runs/run-localbase/record.json");
    fs::create_dir_all(host.record_path.parent().unwrap()).unwrap();
    let head = host.prepare().unwrap();
    let target = "refs/heads/topic/rechecked";
    host.push_ref = Some(target.to_owned());
    host.fast_checks(&head).unwrap();
    let mut fresh = json!({
        "run_id":host.run_id, "status":"running", "final_head":head, "session_id":"fixture-session",
        "review":{"head":head, "verdict":"ACCEPT", "run_id":"run-new-review"},
        "push_publication_request":{"head":head, "may_bind":true, "retry":false},
    });
    let mut old = fresh.clone();
    old["push_publication"] = json!({
        "authority":{"head":head, "target":target, "session":"fixture-session", "review":"old"},
        "pending":{"entered_git":true},
    });
    host.save(&old).unwrap();
    fresh["push_publication_generation"] = json!(1);
    host.save(&fresh).unwrap();
    let saved = commands::read_record(&host.record_path).unwrap();
    assert!(saved["push_publication"].is_null(), "{saved}");
    assert_eq!(saved["admitted_push_ref"], target);
    assert_eq!(host.push(&head).unwrap().as_deref(), Some(target));
    host.save(&fresh).unwrap();
    let saved = commands::read_record(&host.record_path).unwrap();
    assert_eq!(
        saved["push_publication"]["authority"]["head"], head,
        "{saved}"
    );
    assert_ne!(saved["push_publication"]["authority"]["review"], "old");
}

/// The owning host reclaims its admitted cache before pushing the recorded head.
#[cfg(target_os = "linux")]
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
    let target = dir.path().join("build").join("cargo-target");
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

/// A failed Git reply and read-back leave a durable intent for the native host to reload.
#[cfg(unix)]
pub(crate) fn check_host_publication_retry() {
    use pg_worker_core::fast_check_stamp as stamp;

    for target in ["refs/heads/lane/fixture", "refs/heads/topic/fixture"] {
        let root = tempfile::tempdir().unwrap();
        let mut host = local_base_fixture(root.path());
        host.run_id = "run-localbase".into();
        host.record_path = root
            .path()
            .join("runs")
            .join(&host.run_id)
            .join("record.json");
        fs::create_dir_all(host.record_path.parent().unwrap()).unwrap();
        let head = host.prepare().unwrap();
        host.push_ref = Some(target.to_owned());
        host.fast_checks(&head).unwrap();
        let remote = root.path().join("origin.git");
        let record = json!({
            "run_id":host.run_id, "status":"running", "final_head":head, "push_pending":head,
            "session_id":"fixture-session", "review":{"verdict":"ACCEPT", "head":head},
            "push_publication_request":{"head":head, "may_bind":true, "retry":false}
        });
        host.save(&record).unwrap();
        let admitted = commands::read_record(&host.record_path).unwrap();
        assert_eq!(admitted["admitted_push_ref"], target);
        host.push_ref = None;
        assert!(host
            .push(&head)
            .unwrap_err()
            .contains("admitted push ref is missing"));
        host.push_ref = Some("refs/heads/topic/changed".into());
        assert!(host
            .push(&head)
            .unwrap_err()
            .contains("admitted push ref changed"));
        host.push_ref = Some(target.to_owned());

        pg_worker_core::executable_test_support::write_private_executable(
            host.repo.join(".git/hooks/pre-push"),
            "#!/bin/sh\nprintf '%s\\n' hook >>fixture-hooks\n",
        );
        let tools = root.path().join("tools");
        fs::create_dir(&tools).unwrap();
        pg_worker_core::executable_test_support::write_private_executable(
            tools.join("git"),
            concat!(
                "#!/bin/sh\n",
                "if [ \"$3\" = ls-remote ] && [ -f \"$2/drop-read\" ]; then\n",
                "    rm \"$2/drop-read\"\n    exit 71\nfi\n",
                "if [ \"$3\" = --no-replace-objects ] && [ \"$4\" = push ]; then\n",
                "    command -p git \"$@\" || exit $?\n",
                "    touch \"$2/drop-read\"\n    exit 72\nfi\n",
                "command -p git \"$@\"\n",
            ),
        );
        host.tool_path = std::env::join_paths(
            std::iter::once(tools).chain(std::env::split_paths(&host.tool_path)),
        )
        .unwrap()
        .into_string()
        .unwrap();

        let refused = host.push(&head).unwrap_err();
        assert!(refused.starts_with("publication pending:"), "{refused}");
        let saved = commands::read_record(&host.record_path).unwrap();
        assert_eq!(saved["push_publication"]["pending"]["entered_git"], true);
        assert_eq!(saved["admitted_push_ref"], target);
        assert_eq!(git_in(&remote, &["rev-parse", target]), head);
        let receipt = stamp::receipt_ref_for(target);
        let published_receipt = git_in(&host.cwd, &["ls-remote", "--refs", "origin", &receipt]);
        if stamp::is_lane_target(target) {
            let expected = git_in(&host.cwd, &["rev-parse", &stamp::local_receipt_ref(&head)]);
            assert_eq!(published_receipt, format!("{expected}\t{receipt}"));
        } else {
            assert!(published_receipt.is_empty());
        }

        let mut changed = saved.clone();
        changed["session_id"] = json!("different-session");
        fs::write(&host.record_path, changed.to_string()).unwrap();
        assert!(host
            .push(&head)
            .unwrap_err()
            .contains("changed accepted publication"));
        fs::write(&host.record_path, saved.to_string()).unwrap();

        for _ in 0..2 {
            assert_eq!(host.push(&head).unwrap().as_deref(), Some(target));
        }
        assert_eq!(
            fs::read_to_string(host.cwd.join("fixture-hooks")).unwrap(),
            "hook\n"
        );
        assert_eq!(host.reviews_started, 0);
    }
}
