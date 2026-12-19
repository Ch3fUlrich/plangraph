//! Target and activity slot ownership across native writer phases.
use super::super::sandbox_tests::fixture_host;
use super::*;
use serde_json::json;
use std::{fs, path::PathBuf};

fn target_of(host: &Host, session: Option<&str>) -> PathBuf {
    let turn = host
        .writer_command("codex", session, host.record_path.parent().unwrap())
        .unwrap();
    let (_, target) = turn
        .get_envs()
        .find(|(key, _)| *key == "CARGO_TARGET_DIR")
        .unwrap();
    PathBuf::from(target.unwrap())
}

fn pinned(host: &Host, pin: &Placement) {
    fs::create_dir_all(host.record_path.parent().unwrap()).unwrap();
    fs::write(&host.record_path, json!({"cargo_build":pin}).to_string()).unwrap();
}

/// Private targets share the measured host build slot and reuse it when released.
#[test]
fn one_build_slot_admits_the_next_native_writer_after_release() {
    let pool = tempfile::tempdir().unwrap();
    let first_run = tempfile::tempdir().unwrap();
    let next_run = tempfile::tempdir().unwrap();
    let (first, _, _) = fixture_host(&first_run);
    let (mut next, _, _) = fixture_host(&next_run);
    next.run_id = "run-next".into();
    let pin = Placement::legacy(pool.path().join("target"));
    let held = first.claim_build_slot(&pin, 1).unwrap();
    let busy = next.claim_build_slot(&pin, 1).unwrap_err();
    assert!(busy.starts_with(super::super::native_writer::FAST_CHECKS_BUSY));
    drop(held);
    assert!(next.claim_build_slot(&pin, 1).is_ok());
}

#[test]
fn writer_creates_missing_primary_before_configuring_the_sandbox() {
    let pool = tempfile::tempdir().unwrap();
    let run = tempfile::tempdir().unwrap();
    let (host, _, _) = fixture_host(&run);
    let pin = Placement::legacy(pool.path().join("cache/cargo-target"));
    pinned(&host, &pin);

    assert!(!pin.primary.exists());
    assert!(target_of(&host, None).is_dir());
    assert!(pin.primary.is_dir());
}

/// A retained lease must still produce a writable root for the next Codex sandbox.
#[test]
fn writer_recreates_its_missing_target_before_the_second_turn() {
    let run = tempfile::tempdir().unwrap();
    let (host, _, _) = fixture_host(&run);
    let target = target_of(&host, None);
    fs::remove_dir_all(&target).unwrap();

    assert_eq!(target_of(&host, Some("session")), target);
    assert!(target.is_dir());
    assert!(cargo_cache::try_exclusive_lease(&target).unwrap().is_none());
}

#[test]
fn writer_refuses_before_taking_a_slot_when_the_primary_cannot_be_created() {
    let pool = tempfile::tempdir().unwrap();
    let run = tempfile::tempdir().unwrap();
    let (host, _, _) = fixture_host(&run);
    let pin = Placement::legacy(pool.path().join("cargo-target"));
    pinned(&host, &pin);
    fs::write(&pin.primary, "occupied").unwrap();

    let Err(error) = host.writer_command("codex", None, host.record_path.parent().unwrap()) else {
        panic!("an occupied primary must refuse the launch");
    };
    assert!(error.contains("prepare primary Cargo target"), "{error}");
    assert!(error.contains("cargo-target"), "{error}");
    assert!(!cargo_pool::pool_root(&pin.primary).unwrap().exists());
}

#[test]
fn pre_review_cargo_uses_the_shared_build_settings() {
    let run = tempfile::tempdir().unwrap();
    let (host, _, _) = fixture_host(&run);
    let settings = pg_worker_core::rust_build::RustBuild::current();
    let expected = settings.incremental_flag();
    let stale = if expected == "1" { "0" } else { "1" };
    let mut lint = Command::new("cargo");
    lint.env("CARGO_INCREMENTAL", stale)
        .env_remove("CARGO_BUILD_JOBS")
        .env_remove("RUST_TEST_THREADS");

    host.apply_cargo_build(&mut lint).unwrap();

    let setting = |name| {
        lint.get_envs()
            .find(|(key, _)| *key == name)
            .and_then(|(_, value)| value)
            .and_then(|value| value.to_str())
    };
    assert_eq!(setting("CARGO_INCREMENTAL"), Some(expected));
    let jobs = settings.jobs(cargo_pool::host_cores(), 1).to_string();
    assert_eq!(setting("CARGO_BUILD_JOBS"), Some(jobs.as_str()));
    assert_eq!(setting("RUST_TEST_THREADS"), Some(jobs.as_str()));
}

/// A cold lint receives the Cargo budget and identifies the failing check on timeout.
#[test]
fn pre_review_lint_reports_the_cargo_operation_and_budget() {
    let args = "clippy -p pg-spawnd";
    let mut cargo = Command::new("cargo");
    cargo.args(args.split_ascii_whitespace());
    let error = run_pre_review_lint(&mut cargo, args, |_, budget| {
        assert_eq!(budget, Duration::from_secs(900));
        Err(io::Error::new(io::ErrorKind::TimedOut, "command timed out"))
    })
    .unwrap_err();
    assert_eq!(
        error,
        "cargo clippy -p pg-spawnd timed out after 900 seconds"
    );
}

/// A format success followed by a cold Clippy timeout names the package that timed out.
#[test]
fn pre_review_clippy_uses_the_build_limit_and_labels_a_timeout() {
    let commands = [("fmt -- --check", false), ("clippy -p fixture", true)];
    for (args, times_out) in commands {
        let mut cargo = Command::new("cargo");
        cargo.args(args.split_ascii_whitespace());
        let result = run_pre_review_lint(&mut cargo, args, |command, budget| {
            assert_eq!(command.get_program(), "cargo");
            assert_eq!(budget, Duration::from_secs(900));
            if times_out {
                Err(io::Error::new(io::ErrorKind::TimedOut, "command timed out"))
            } else {
                Ok(Output {
                    status: std::process::ExitStatus::default(),
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                })
            }
        });
        if times_out {
            assert_eq!(
                result.unwrap_err(),
                "cargo clippy -p fixture timed out after 900 seconds"
            );
        } else {
            result.unwrap();
        }
    }
}

#[test]
fn two_runs_get_two_targets_for_turns_and_checks_without_waiting() {
    let pool = tempfile::tempdir().unwrap();
    let first_run = tempfile::tempdir().unwrap();
    let second_run = tempfile::tempdir().unwrap();
    let (first, _, _) = fixture_host(&first_run);
    let (mut second, _, _) = fixture_host(&second_run);
    second.run_id = "run-second".into();
    let pin = Placement::legacy(pool.path().join("target"));
    for host in [&first, &second] {
        pinned(host, &pin);
    }
    let a = target_of(&first, None);
    let b = target_of(&second, None);
    assert_ne!(a, b);
    assert!(a.ends_with("run-sandbox") && b.ends_with("run-second"));
    assert_eq!(target_of(&first, Some("session")), a);
    let checks = first.fast_checks_command().unwrap();
    for name in ["CARGO_TARGET_DIR", "CARGO_BUILD_BUILD_DIR"] {
        assert!(checks
            .get_envs()
            .any(|(key, value)| key == name && value == Some(a.as_os_str())));
    }
    assert!(cargo_cache::try_exclusive_lease(&a).unwrap().is_none());
    drop(first);
    assert!(cargo_cache::try_exclusive_lease(&a).unwrap().is_some());
    assert!(cargo_cache::try_exclusive_lease(&b).unwrap().is_none());
}

#[test]
fn a_resumed_run_gets_its_old_target_back_and_a_completed_run_removes_it() {
    let pool = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let pin = Placement::legacy(pool.path().join("target"));
    let (first, _, _) = fixture_host(&dir);
    pinned(&first, &pin);
    let target = target_of(&first, None);
    fs::write(target.join("compiled"), "warm").unwrap();
    drop(first);
    let again = tempfile::tempdir().unwrap();
    let (mut resumed, _, _) = fixture_host(&again);
    pinned(&resumed, &pin);
    assert_eq!(target_of(&resumed, Some("session")), target);
    assert_eq!(fs::read_to_string(target.join("compiled")).unwrap(), "warm");
    resumed.end_cargo_target(false);
    assert!(
        target.join("compiled").exists(),
        "an unfinished run keeps it"
    );
    assert_eq!(target_of(&resumed, None), target);
    resumed.end_cargo_target(true);
    assert!(!target.exists(), "a completed run removes it");
}

/// Gate planning uses the committed head even when the worktree contains other inputs.
#[test]
fn pre_review_lint_plan_uses_only_committed_paths() {
    use pg_worker_core::{executable_test_support::write_executable, git_test_support};

    let run = tempfile::tempdir().unwrap();
    let (mut host, _, worktree) = fixture_host(&run);
    let git = |args: &[&str]| {
        let output = git_test_support::command(&worktree)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    };
    let base_pin = host.base_pin();
    git(&["update-ref", &base_pin, "HEAD"]);
    fs::write(worktree.join("committed file.rs"), "// committed\n").unwrap();
    git(&["add", "committed file.rs"]);
    git(&["commit", "-qm", "writer change"]);

    fs::create_dir(worktree.join("rust")).unwrap();
    fs::create_dir(worktree.join("tools")).unwrap();
    fs::create_dir(worktree.join("reviews")).unwrap();
    for path in [
        "rust/Cargo.toml",
        "tools/ci_select.py",
        "reviews/status.txt",
    ] {
        fs::write(worktree.join(path), "").unwrap();
    }
    let bin = run.path().join("bin");
    fs::create_dir(&bin).unwrap();
    write_executable(
        bin.join("plangraph"),
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > lint-plan-args\n",
    );
    host.tool_path = format!("{}:{}", bin.display(), host.tool_path);
    host.pre_review_lints().unwrap();

    assert_eq!(
        fs::read_to_string(worktree.join("lint-plan-args")).unwrap(),
        format!("fast-checks\n--plan\n--base\n{base_pin}\n--files\ncommitted file.rs\n"),
    );
    assert!(worktree.join("reviews/status.txt").is_file());
}

/// The writer's report must stay in place without widening the committed lint plan.
#[test]
fn pre_review_lint_plan_uses_committed_paths_with_status_present() {
    let dir = tempfile::tempdir().unwrap();
    let (mut host, _, cwd) = fixture_host(&dir);
    let git = |args: &[&str]| {
        super::super::output(pg_worker_core::git_test_support::command(&cwd).args(args)).unwrap()
    };
    git(&["update-ref", &host.base_pin(), "HEAD"]);
    fs::create_dir_all(cwd.join("rust/pg-spawnd/src")).unwrap();
    fs::write(cwd.join("rust/pg-spawnd/src/committed change.rs"), "").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "change"]);
    for path in [
        "rust/Cargo.toml",
        "tools/ci_select.py",
        "reviews/status.txt",
    ] {
        fs::create_dir_all(cwd.join(path).parent().unwrap()).unwrap();
        fs::write(cwd.join(path), "").unwrap();
    }
    pg_worker_core::executable_test_support::write_private_executable(
        dir.path().join("plangraph"),
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > plan-args\n",
    );
    host.tool_path = format!("{}:{}", dir.path().display(), host.tool_path);
    host.pre_review_lints().unwrap();
    let args = fs::read_to_string(cwd.join("plan-args")).unwrap();
    assert!(
        args.ends_with("--files\nrust/pg-spawnd/src/committed change.rs\n"),
        "{args}"
    );
    assert!(cwd.join("reviews/status.txt").is_file());
}

/// Each selected crate gets its own Cargo process and deadline before review.
#[test]
fn pre_review_clippy_runs_each_planned_package_separately() {
    use pg_worker_core::{executable_test_support::write_executable, git_test_support};

    let pool = tempfile::tempdir().unwrap();
    let run = tempfile::tempdir().unwrap();
    let (mut host, _, cwd) = fixture_host(&run);
    let base = host.base_pin();
    let output = git_test_support::command(&cwd)
        .args(["update-ref", &base, "HEAD"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    for path in ["rust/Cargo.toml", "tools/ci_select.py"] {
        fs::create_dir_all(cwd.join(path).parent().unwrap()).unwrap();
        fs::write(cwd.join(path), "").unwrap();
    }
    pinned(&host, &Placement::legacy(pool.path().join("cargo-target")));
    write_executable(
        run.path().join("plangraph"),
        "#!/bin/sh\nprintf '%s\\n' 'rust/clippy: cargo clippy --manifest-path rust/Cargo.toml -p pg-spawnd -p pg-worker-core --all-targets -- -D warnings'\n",
    );
    write_executable(
        run.path().join("cargo"),
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> lint-invocations\n",
    );
    host.tool_path = format!("{}:{}", run.path().display(), host.tool_path);
    host.pre_review_lints().unwrap();
    assert_eq!(
        fs::read_to_string(cwd.join("lint-invocations")).unwrap(),
        concat!(
            "clippy --manifest-path rust/Cargo.toml --all-targets -p pg-spawnd -- -D warnings\n",
            "clippy --manifest-path rust/Cargo.toml --all-targets -p pg-worker-core -- -D warnings\n"
        ),
    );
}

/// A cold Clippy compile gets the Rust check budget and reports its identity on timeout.
#[test]
fn pre_review_clippy_uses_the_cold_build_budget_and_names_its_timeout() {
    let dir = tempfile::tempdir().unwrap();
    let (mut host, _, cwd) = fixture_host(&dir);
    let git = |args: &[&str]| {
        super::super::output(pg_worker_core::git_test_support::command(&cwd).args(args)).unwrap()
    };
    git(&["update-ref", &host.base_pin(), "HEAD"]);
    for path in ["rust/Cargo.toml", "tools/ci_select.py"] {
        fs::create_dir_all(cwd.join(path).parent().unwrap()).unwrap();
        fs::write(cwd.join(path), "").unwrap();
    }
    pg_worker_core::executable_test_support::write_private_executable(
        dir.path().join("plangraph"),
        "#!/bin/sh\nprintf '%s\\n' 'rust/clippy: cargo clippy -p fixture'\n",
    );
    host.tool_path = format!("{}:{}", dir.path().display(), host.tool_path);
    let error = host
        .pre_review_lints_with(|command, timeout| {
            assert!(command.get_args().any(|arg| arg == "clippy"));
            assert_eq!(timeout, Duration::from_secs(900));
            Err(io::Error::new(io::ErrorKind::TimedOut, "command timed out"))
        })
        .unwrap_err();
    assert_eq!(error, "cargo clippy -p fixture timed out after 900 seconds");
}
