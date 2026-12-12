use std::{
    fs,
    path::Path,
    process::{Command, Output},
};
/// Run a Git command with the fixture identity and isolated configuration.
pub(super) fn git(repo: &Path, args: &[&str]) -> String {
    let mut cmd = pg_worker_core::git_test_support::command(repo);
    let out = cmd
        .current_dir(repo)
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().into()
}
/// Wait until the fixture can be executed before repo-sync probes it without retries.
#[cfg(unix)]
pub(super) fn write_systemctl(root: &Path, script: impl AsRef<str>) {
    pg_worker_core::executable_test_support::write_ready_script(
        &root.join("bin"),
        "systemctl",
        script.as_ref(),
    );
}

/// Build a local checkout one commit behind its origin.
pub(super) fn fixture() -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        fs::create_dir(tmp.path().join("bin")).unwrap();
        write_systemctl(tmp.path(), "#!/bin/sh\nexit 0\n");
        pg_worker_core::executable_test_support::write_ready_script(
            &tmp.path().join("bin"),
            "process-inventory",
            "#!/bin/sh\nprintf '%s\\n' '[[],false]'\n",
        );
    }
    let seed = tmp.path().join("source");
    fs::create_dir(&seed).unwrap();
    git(&seed, &["init", "-qb", "main"]);
    fs::write(seed.join("file"), "one").unwrap();
    git(&seed, &["add", "."]);
    git(&seed, &["commit", "-qm", "one"]);
    git(tmp.path(), &["clone", "-q", "source", "checkout"]);
    fs::write(seed.join("file"), "two").unwrap();
    git(&seed, &["commit", "-qam", "two"]);
    tmp
}
/// pg-repo-sync with the fixture as HOME and an empty XDG config home, so its Git calls
/// (which drop inherited GIT_* variables) never read the host's global Git config.
pub(super) fn sync_command(cwd: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_pg-repo-sync"));
    cmd.current_dir(cwd)
        .env("HOME", cwd)
        .env("XDG_CONFIG_HOME", cwd.join(".config"))
        .env_remove("PG_REPO_SYNC_TIMEOUT_SECS")
        .env(
            "PATH",
            format!(
                "{}:{}",
                cwd.join("bin").display(),
                std::env::var("PATH").unwrap()
            ),
        );
    #[cfg(unix)]
    cmd.env("PG_PROCESS_INVENTORY", "reader")
        .env("PG_PROCESS_CWD_READER", cwd.join("bin/process-inventory"));
    cmd
}
/// Capture the sync binary output for the fixture checkout.
pub(super) fn run(cwd: &Path, args: &[&str]) -> Output {
    sync_command(cwd).args(args).output().unwrap()
}
