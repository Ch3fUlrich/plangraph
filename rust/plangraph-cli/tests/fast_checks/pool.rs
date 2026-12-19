#[cfg(unix)]
use super::write_fixture_selector;
use super::{fast_checks_with_fixture_target, fixture_pytest, fs, git, replay};

#[test]
fn owned_fast_checks_removes_checkout_and_keeps_exact_head_stamp() {
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    let cache = tempfile::tempdir().unwrap();
    let pytest = fixture_pytest::install_pytest_fixture(cache.path());
    git(root, &["init", "-q"]);
    fs::write(root.join(".gitignore"), "/generated\n").unwrap();
    replay::install_policy_fixture(root);
    let tools = root.join("tools");
    fs::create_dir_all(tools.join("split")).unwrap();
    for name in [
        "split/scrub_check.py",
        "check_file_size.py",
        "check_new_code_lang.py",
        "check_changelog_docs.py",
        "ci_commit_gate.py",
    ] {
        fs::write(tools.join(name), "pass\n").unwrap();
    }
    fs::write(tools.join("ci_select.py"), "print('pytest=true')\n").unwrap();
    fs::write(tools.join("affected_tests.py"),
        "import os, pathlib, sys\nassert pathlib.Path.cwd() != pathlib.Path(os.environ['ORIGINAL_CHECKOUT'])\npathlib.Path('generated').write_text('test output')\nprint('fixture-owned-stdout')\nprint('fixture-owned-stderr', file=sys.stderr)\nsys.exit(int(os.environ.get('FIXTURE_FAIL', '0')))\n").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "base"]);
    let base = git(root, &["rev-parse", "HEAD"]);
    // A host with a data drive configures the one setting; the home cache is never created.
    let home = tempfile::tempdir().unwrap();
    let run = |fail: &str| {
        fast_checks_with_fixture_target(&cache.path().join("cargo"))
            .current_dir(root)
            .args(["fast-checks", "--owned-worktree", "--base", &base])
            .env("PLANGRAPH_PYTHON", &pytest)
            .env("HOME", home.path())
            .env("ORIGINAL_CHECKOUT", root)
            .env("FIXTURE_FAIL", fail)
            .output()
            .unwrap()
    };
    let before = git(root, &["worktree", "list", "--porcelain"]);
    for fail in ["0", "1"] {
        git(root, &["commit", "--allow-empty", "-qm", fail]);
        let commit = git(root, &["rev-parse", "HEAD"]);
        let output = run(fail);
        assert_eq!(output.status.success(), fail == "0", "{output:?}");
        assert!(String::from_utf8_lossy(&output.stdout)
            .lines()
            .any(|line| line == "fixture-owned-stdout"));
        assert!(String::from_utf8_lossy(&output.stderr)
            .lines()
            .any(|line| line == "fixture-owned-stderr"));
        // Completed checks leave a receipt for the head, green only when they pass.
        let receipt =
            fs::read_to_string(root.join(".git/plangraph-state/fast-checks").join(&commit))
                .unwrap();
        let verdict = if fail == "0" { "green" } else { "red" };
        assert!(
            receipt.starts_with(&format!("head {commit}\nresult {verdict}\n")),
            "{receipt}"
        );
        assert!(
            receipt.contains(&format!("check affected-tests rc={fail} wall=")),
            "{receipt}"
        );
        // The receipt also travels as one parentless commit holding only that receipt.
        let local = format!("refs/plangraph/receipts/{commit}");
        assert_eq!(
            git(root, &["show", &format!("{local}:{commit}")]),
            receipt.trim()
        );
        assert_eq!(git(root, &["rev-list", "--count", &local]), "1");
        // Nothing disposable stays; the leased slot keeps its own checkout, moved to this head.
        let listed = git(root, &["worktree", "list", "--porcelain"]);
        let (kept, others): (Vec<_>, Vec<_>) = listed
            .split("\n\n")
            .partition(|block| block.lines().next().is_some_and(|l| l.ends_with(".src")));
        assert_eq!(others.join("\n\n").replace(&commit, &base), before);
        assert_eq!(kept.len(), 1, "{listed}");
        assert!(kept[0].contains(&format!("HEAD {commit}")), "{listed}");
        assert!(!root.join("generated").exists());
    }
    assert!(!home.path().join(".cache/plangraph").exists());
    // A check leases its own pool slot of that cache, never the writers' primary.
    assert!(cache
        .path()
        .join("cargo-pool/slot-1.plangraph-lock")
        .exists());
    assert!(!cache.path().join("cargo.lease.json").exists());
}

#[cfg(unix)]
#[test]
fn a_busy_pool_exits_75_and_prints_the_holders() {
    use pg_worker_core::{cargo_pool, cargo_run_target, executable_test_support::write_script};

    // The parent fixture and every child use the same pool despite changing host load.
    let count = 3;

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
        // The test owns the pool leases and the fixture Cargo process exits before cleanup.
        #[cfg(target_os = "linux")]
        pg_worker_core::disk_runtime::test_support::set_command_reader(
            &mut command,
            fixture.path(),
        );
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
        command.env(
            cargo_pool::POOL_SLOTS_ENV,
            if one_slot { 1 } else { count }.to_string(),
        );
        command.output().unwrap()
    };
    let run = |wait, args: &[&str], leased: Option<&std::path::Path>| {
        run_in(&fixture.path().join("state"), wait, args, leased, false)
    };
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
            &[],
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

#[cfg(unix)]
#[test]
fn a_warm_checkout_rechecks_only_the_changed_crate_and_its_dependents() {
    use pg_worker_core::{rust_build::RustBuild, worktree::refresh_persistent};
    use std::{path::Path, process::Command};

    let fixture = tempfile::tempdir().unwrap();
    let repo = fixture.path().join("repo");
    let slot = fixture.path().join("slot.src");
    fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    fs::write(
        repo.join("Cargo.toml"),
        "[workspace]\nresolver = '2'\nmembers = ['changed', 'consumer', 'independent']\n",
    )
    .unwrap();
    for (name, dependencies) in [
        ("changed", ""),
        (
            "consumer",
            "[dependencies]\nchanged = { path = '../changed' }\n",
        ),
        ("independent", ""),
    ] {
        let path = repo.join(name);
        fs::create_dir_all(path.join("src")).unwrap();
        fs::write(
            path.join("Cargo.toml"),
            format!(
                "[package]\nname = '{name}'\nversion = '0.1.0'\nedition = '2021'\n{dependencies}"
            ),
        )
        .unwrap();
        fs::write(path.join("src/lib.rs"), "pub const VALUE: usize = 1;\n").unwrap();
    }
    fs::write(repo.join(".gitignore"), "target/\nCargo.lock\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "base"]);
    let base = git(&repo, &["rev-parse", "HEAD"]);
    refresh_persistent(&repo, &slot, &base).unwrap();
    // A worktree's stat data can differ from its index even when file contents agree.
    let unchanged = slot.join("independent/src/lib.rs");
    let older = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_500_000_000);
    fs::File::open(&unchanged)
        .unwrap()
        .set_modified(older)
        .unwrap();
    let check = |cwd: &Path| {
        let mut command = Command::new(env!("CARGO"));
        command.env("CARGO_TERM_COLOR", "always");
        RustBuild::resolve(None, &|_| None).apply_suite(&mut command, 1);
        let output = command
            .args(["check", "--offline", "--verbose", "--workspace"])
            .current_dir(cwd)
            .env("CARGO_TARGET_DIR", cwd.join("target"))
            .env("CARGO_BUILD_BUILD_DIR", cwd.join("target"))
            .env("RUSTC_WRAPPER", "")
            .env("RUSTC_WORKSPACE_WRAPPER", "")
            .env("CARGO_LOG", "cargo::core::compiler::fingerprint=info")
            .output()
            .unwrap();
        let trace = String::from_utf8(output.stderr).unwrap();
        assert!(output.status.success(), "{trace}");
        trace
    };
    let cold = check(&slot);
    assert!(cold.contains("Checking independent"), "{cold}");
    fs::write(
        repo.join("changed/src/lib.rs"),
        "pub const VALUE: usize = 20;\n",
    )
    .unwrap();
    git(&repo, &["commit", "-qam", "change one crate"]);
    let head = git(&repo, &["rev-parse", "HEAD"]);
    let registration = fs::read(slot.join(".git")).unwrap();
    refresh_persistent(&repo, &slot, &head).unwrap();
    assert_eq!(fs::read(slot.join(".git")).unwrap(), registration);
    assert_eq!(fs::metadata(unchanged).unwrap().modified().unwrap(), older);
    let warm = check(&slot);
    assert!(warm.contains("Checking changed"), "{warm}");
    assert!(warm.contains("Checking consumer"), "{warm}");
    assert!(warm.contains("Fresh independent"), "{warm}");
    assert!(!warm.contains("Checking independent"), "{warm}");
}
