use super::sandbox_tests::fixture_host;
use super::*;

/// A native turn that changes the shared hooks checkout fails before head admission.
#[test]
#[cfg(target_os = "linux")]
fn native_turn_reports_a_changed_shared_hooks_path_as_a_gate_failure() {
    let dir = tempfile::tempdir().unwrap();
    let (mut host, repo, cwd) = fixture_host(&dir);
    assert!(pg_worker_core::git_test_support::command(&repo)
        .args(["config", "--local", "core.hooksPath", "fixture-hooks"])
        .status()
        .unwrap()
        .success());

    // Run only Git against the fixture worktree. The guard must take priority over any
    // error from the writer invocation, including an invocation without a session line.
    super::test_seam::install(
        Some(
            ["git", "config", "--local", "core.hooksPath", "other-hooks"]
                .map(str::to_owned)
                .into(),
        ),
        None,
    );
    fs::create_dir(host.record_path.parent().unwrap()).unwrap();
    let mut record = json!({"run_id":host.run_id});
    let result = native_writer::batch_turn(&mut host, &mut record, None, "fixture");
    super::test_seam::install(None, None);
    assert_eq!(host.cwd, cwd);
    let (code, error) = result.unwrap_err();
    assert_eq!(code, 7);
    assert_eq!(record["result"], "GATEFAIL");
    assert_eq!(record["gitconfig_gate_failure"], error);
    assert!(
        error.starts_with("GATEFAIL")
            && error.contains("fixture-hooks")
            && error.contains("other-hooks"),
        "{error}"
    );
}
