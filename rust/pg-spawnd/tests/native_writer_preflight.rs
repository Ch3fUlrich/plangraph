//! Live checks for the native writer's Codex workspace-write sandbox.

#[cfg(unix)]
use pg_worker_core::{git_test_support, host_readiness};
#[cfg(unix)]
use std::path::Path;
use std::{fs, process::Command};

/// Run a Git setup command with fixture-local identity and configuration.
#[cfg(unix)]
fn git(cwd: &Path, args: &[&str]) -> String {
    let output = git_test_support::command(cwd).args(args).output().unwrap();
    assert!(output.status.success(), "{args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap().trim().into()
}

/// Use the same roots and Rust write probe as a native resumed turn.
#[cfg(unix)]
#[test]
#[ignore = "requires the enforced Codex workspace-write sandbox on the owning host"]
fn writable_after_resume_can_commit() {
    let build = std::env::var_os("CARGO_TARGET_DIR").expect("inherited Cargo target");
    let fixture = tempfile::tempdir_in(build).unwrap();
    let root = fixture.path();
    let writer = root.join("writer");
    let neighbor = root.join("neighbor");
    let target = root.join("target");
    fs::create_dir(&target).unwrap();
    git(root, &["init", "-qb", "main"]);
    git(root, &["commit", "--allow-empty", "-qm", "base"]);
    git(
        root,
        &["worktree", "add", "--detach", writer.to_str().unwrap()],
    );
    git(
        root,
        &["worktree", "add", "--detach", neighbor.to_str().unwrap()],
    );

    let sandbox = |argv: &[&std::ffi::OsStr]| {
        let mut roots = host_readiness::writer_git_dirs(&writer, None).unwrap();
        roots.push(target.clone());
        Command::new("codex")
            .current_dir(&writer)
            .arg("sandbox")
            .args(host_readiness::writer_sandbox_args(&roots).unwrap())
            .args(["-c", "approval_policy=never", "--"])
            .args(argv)
            .env("GIT_AUTHOR_NAME", "tester")
            .env("GIT_AUTHOR_EMAIL", "tester@example.com")
            .env("GIT_COMMITTER_NAME", "tester")
            .env("GIT_COMMITTER_EMAIL", "tester@example.com")
            .output()
            .unwrap()
    };
    let dirs = host_readiness::writer_git_dirs(&writer, None).unwrap();
    assert_ne!(dirs[0], dirs[1]);
    let objects = dirs[0].join("objects");
    let probe = sandbox(&[
        env!("CARGO_BIN_EXE_pg-spawnd").as_ref(),
        "--child-check-writes".as_ref(),
        "git".as_ref(),
        dirs[0].as_os_str(),
        "git".as_ref(),
        dirs[1].as_os_str(),
        "git".as_ref(),
        objects.as_os_str(),
        "cargo".as_ref(),
        target.as_os_str(),
    ]);
    assert!(probe.status.success(), "{probe:?}");

    let probe = sandbox(&[
        env!("CARGO_BIN_EXE_pg-spawnd").as_ref(),
        "--child-check-writes".as_ref(),
        "git".as_ref(),
        neighbor.as_os_str(),
    ]);
    assert!(
        !probe.status.success(),
        "neighbor write unexpectedly allowed"
    );
    assert!(String::from_utf8_lossy(&probe.stderr).contains("preflight_write: git"));

    let starting_head = git(&writer, &["rev-parse", "HEAD"]);
    for subject in ["fresh", "resumed"] {
        let output =
            sandbox(&["git", "commit", "--allow-empty", "-qm", subject].map(std::ffi::OsStr::new));
        assert!(output.status.success(), "{output:?}");
    }
    assert_eq!(git(&writer, &["rev-parse", "HEAD~2"]), starting_head);
    assert_eq!(git(&neighbor, &["rev-parse", "HEAD"]), starting_head);
}

#[cfg(windows)]
#[test]
#[ignore = "requires a working Windows Codex workspace-write sandbox"]
fn windows_native_preflight_probes_git_and_cargo_writes() {
    let directory = tempfile::tempdir().unwrap();
    let checkout = directory.path().join("checkout");
    let target = directory.path().join("target");
    for path in [&checkout, &target] {
        fs::create_dir(path).unwrap();
    }
    assert!(pg_worker_core::git_test_support::command(&checkout)
        .args(["init", "-q"])
        .status()
        .unwrap()
        .success());
    let git = checkout.join(".git");
    let roots = pg_worker_core::host_readiness::writer_sandbox_args(&[git.clone(), target.clone()])
        .unwrap();
    let output = Command::new("codex")
        .current_dir(&checkout)
        .arg("sandbox")
        .args(roots)
        .args([
            "-c",
            "approval_policy=never",
            "--",
            env!("CARGO_BIN_EXE_pg-spawnd"),
            "--child-check-writes",
            "git",
        ])
        .arg(&git)
        .arg("git")
        .arg(git.join("objects"))
        .arg("cargo")
        .arg(&target)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
