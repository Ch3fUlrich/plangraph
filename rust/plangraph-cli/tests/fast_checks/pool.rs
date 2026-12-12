use super::{fast_checks_with_fixture_target, fs, git, write_fixture_selector};

#[cfg(unix)]
#[test]
fn a_busy_pool_exits_75_and_prints_the_holders() {
    use pg_worker_core::{cargo_pool, cargo_run_target, executable_test_support::write_script};

    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    let fixture = tempfile::tempdir().unwrap();
    let primary = fixture.path().join("target");
    git(root, &["init", "-q"]);
    write_fixture_selector(root);
    fs::write(root.join("README.md"), "Slot checkout fixture\n").unwrap();
    for (dir, name) in [
        ("worker", "pg-worker"),
        ("spikes/temporal-spike", "temporal-spike"),
    ] {
        let dir = root.join("rust").join(dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("Cargo.toml"),
            format!("[package]\nname = '{name}'\n"),
        )
        .unwrap();
    }
    fs::write(root.join("rust/Cargo.toml"), "[workspace]\nmembers = []\n").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "base"]);
    let base = git(root, &["rev-parse", "HEAD"]);
    fs::create_dir_all(root.join("rust/worker/tests")).unwrap();
    fs::write(root.join("rust/worker/tests/fixture.rs"), "").unwrap();
    git(root, &["add", "rust/worker/tests/fixture.rs"]);
    git(root, &["commit", "-qm", "head"]);
    let head = git(root, &["rev-parse", "HEAD"]);

    write_script(
        fixture.path(),
        "python3",
        "#!/bin/sh\ncase \"$1\" in tools/ci_select.py) echo rust-worker=true;; esac\n",
    );
    write_script(
        fixture.path(),
        "cargo",
        "#!/bin/sh\necho \"fixture-cargo-ran $CARGO_TARGET_DIR\" >&2\nexit 75\n",
    );
    let path = std::env::join_paths(
        std::iter::once(fixture.path().to_path_buf())
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let run_in = |state: &std::path::Path,
                  wait: &str,
                  args: &[&str],
                  leased: Option<&std::path::Path>,
                  one_slot| {
        let mut command = fast_checks_with_fixture_target(&primary);
        if let Some(slot) = leased {
            command.env("CARGO_TARGET_DIR", slot);
        }
        command
            .current_dir(root)
            .args(["fast-checks", "--base", &base])
            .args(args)
            .env("PATH", &path)
            .env("HOME", fixture.path())
            .env("CARGO_HOME", fixture.path())
            .env("PLANGRAPH_STATE_DIR", state)
            .env("PG_FAST_CHECK_SLOT_WAIT_S", wait);
        if wait.is_empty() {
            command.env_remove("PG_FAST_CHECK_SLOT_WAIT_S");
        }
        if one_slot {
            command.env("PLANGRAPH_POOL_SLOTS", "1");
        }
        command.output().unwrap()
    };
    let run = |wait, args: &[&str], leased: Option<&std::path::Path>| {
        run_in(&fixture.path().join("state"), wait, args, leased, false)
    };
    let count = cargo_pool::configured_slot_count(&primary);
    let held: Vec<_> = (0..count)
        .map(|i| cargo_pool::acquire_slot(&primary, count, &format!("busy-{i}"), None).unwrap())
        .collect();
    let start = std::time::Instant::now();
    let busy = run("1", &["--owned-worktree"], None);
    assert_eq!(busy.status.code(), Some(75), "{busy:?}");
    assert!(start.elapsed() >= std::time::Duration::from_secs(1));
    let stderr = String::from_utf8(busy.stderr).unwrap();
    assert!(stderr.contains("waiting up to 1s for a slot"), "{stderr}");
    for i in 0..count {
        assert_eq!(
            stderr
                .matches(&format!("slot {i} held by busy-{i} pid="))
                .count(),
            2,
            "{stderr}"
        );
    }
    assert!(!stderr.contains("fixture-cargo-ran"), "{stderr}");
    let now = pg_worker_core::run::finalize::now() as u64;
    let waits = cargo_pool::check_queue_waits(&fixture.path().join("state"), now).unwrap();
    assert_eq!(waits.len(), 1, "{waits:?}");
    let wait = &waits[0];
    assert!(
        wait.finished.is_some() && wait.waited_ms >= 1000,
        "{wait:?}"
    );
    assert_eq!(wait.queued_on.len(), count - 1);
    for (index, holder) in wait.queued_on.iter().enumerate() {
        let expected = format!("busy-{}", index + 1);
        assert_eq!(holder.run_id.as_deref(), Some(expected.as_str()));
        assert_eq!(holder.pid, Some(std::process::id()));
        assert_ne!(
            holder.lock_path,
            pg_worker_core::cargo_cache::lease_lock_path(&primary).unwrap()
        );
    }
    assert!(stderr
        .lines()
        .last()
        .unwrap()
        .starts_with("fast-checks: cargo pool busy: nothing checked"));
    let stamp = pg_worker_core::worktree::fast_check_stamp(root, &head).unwrap();
    let reference = pg_worker_core::fast_check_stamp::local_receipt_ref(&head);
    assert!(!stamp.exists());
    assert!(git(root, &["for-each-ref", &reference]).is_empty());
    let writer = cargo_run_target::acquire_run_target(&primary, "writer-fixture", 0).unwrap();
    for one_slot in [false, true] {
        let isolated = run_in(
            &fixture.path().join("state"),
            "",
            &["--owned-worktree"],
            Some(&writer.path),
            one_slot,
        );
        assert_eq!(isolated.status.code(), Some(1), "{isolated:?}");
        let stderr = String::from_utf8_lossy(&isolated.stderr);
        let target = stderr
            .lines()
            .find_map(|line| line.strip_prefix("fixture-cargo-ran "))
            .expect("the check runs cargo without a warm check slot");
        let target = std::path::Path::new(target);
        assert!(target.starts_with(cargo_pool::pool_root(&primary).unwrap()));
        assert!(held.iter().all(|lease| lease.path != target));
        assert_ne!(target, writer.path);
        assert!(!target.exists(), "the temporary target was cleaned up");
        assert!(writer.path.exists());
    }

    let direct = run("0", &[], None);
    assert_eq!(direct.status.code(), Some(75), "{direct:?}");
    assert!(String::from_utf8_lossy(&direct.stdout).contains("fast-checks slot wait seconds:"));
    assert!(String::from_utf8_lossy(&direct.stderr)
        .lines()
        .last()
        .unwrap()
        .starts_with("fast-checks: cargo pool busy"));
    let invalid = run("99999", &[], None);
    assert_eq!(invalid.status.code(), Some(1), "{invalid:?}");
    assert!(String::from_utf8_lossy(&invalid.stderr)
        .contains("PG_FAST_CHECK_SLOT_WAIT_S must be whole seconds from 0 to 7200"));
    assert!(run("99999", &["--plan", "--files", "README.md"], None)
        .status
        .success());

    drop(held);
    let failed = run("0", &["--owned-worktree"], None);
    assert_eq!(failed.status.code(), Some(1), "{failed:?}");
    assert!(String::from_utf8_lossy(&failed.stderr).contains("fixture-cargo-ran"));
    let red = fs::read_to_string(&stamp).unwrap();
    assert!(
        red.contains("result red\n") && red.contains("rc=75 wall="),
        "{red}"
    );
    assert_eq!(
        git(root, &["show", &format!("{reference}:{head}")]),
        red.trim()
    );
    #[cfg(target_os = "linux")]
    {
        let slots: Vec<_> = (0..count)
            .map(|i| {
                cargo_pool::acquire_slot(&primary, count, &format!("writer-{i}"), None).unwrap()
            })
            .collect();
        let slot = &slots[count - 1].path;
        let inherited = run("0", &["--owned-worktree"], Some(slot));
        assert_eq!(inherited.status.code(), Some(1), "{inherited:?}");
        let stderr = String::from_utf8_lossy(&inherited.stderr);
        assert!(
            stderr.contains(&format!("fixture-cargo-ran {}", slot.display())),
            "{stderr}"
        );
        assert!(slot
            .with_file_name(format!(
                "{}.src",
                slot.file_name().unwrap().to_str().unwrap()
            ))
            .join("README.md")
            .is_file());
        assert!(pg_worker_core::cargo_cache::try_exclusive_lease(slot)
            .unwrap()
            .is_none());
    }

    // A queue record that cannot be written only warns: the admitted check still runs.
    let blocked = fixture.path().join("not-a-directory");
    fs::write(&blocked, "file").unwrap();
    let unrecorded = run_in(&blocked, "0", &["--owned-worktree"], None, false);
    let stderr = String::from_utf8_lossy(&unrecorded.stderr);
    assert!(stderr.contains("fixture-cargo-ran"), "{stderr}");
}
