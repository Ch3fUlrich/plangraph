use super::*;

fn open_findings(fixture: &Fixture) -> Vec<Value> {
    let output = fixture.command(&[
        "oversight",
        "inbox",
        "--role",
        "attended-impl",
        "--json",
        "--open",
    ]);
    assert!(output.status.success(), "{output:?}");
    let out = String::from_utf8(output.stdout).unwrap();
    serde_json::from_str(out.split_once('\n').unwrap().1).unwrap()
}

#[test]
fn pending_checks_and_lock_contention_defer_quietly() {
    let fixture = Fixture::new();
    fixture.checks(None);
    let pending = fixture.run();
    assert!(pending.status.success(), "{pending:?}");
    assert!(String::from_utf8_lossy(&pending.stdout).contains("DEFER"));
    let shared = fixture.shared.join("example~fixture");
    let lock = fs::File::create(shared.join("rollout.plangraph-lock")).unwrap();
    lock.lock().unwrap();
    fixture.checks(Some("success"));
    let blocked = fixture.run();
    assert!(blocked.status.success(), "{blocked:?}");
    assert!(String::from_utf8_lossy(&blocked.stdout).contains("DEFER"));
    assert!(open_findings(&fixture).is_empty());
    assert_eq!(
        Fixture::git_at(&fixture.repo, &["rev-parse", "HEAD"]),
        fixture.base
    );
}

#[test]
fn local_install_failure_is_retryable_and_success_clears_the_findings() {
    let fixture = Fixture::new();
    fixture.checks(Some("success"));
    let program = fixture.tools.join("cargo");
    let cargo = fs::read(&program).unwrap();
    write_executable(&program, "#!/bin/sh\necho 'disk unavailable' >&2\nexit 1\n");
    let failed = fixture.run();
    assert_eq!(failed.status.code(), Some(1), "{failed:?}");
    assert_eq!(
        Fixture::git_at(&fixture.repo, &["rev-parse", "HEAD"]),
        fixture.base
    );
    assert!(!fixture.home.join("requests").exists());
    assert!(!open_findings(&fixture).is_empty());
    write_executable(program, cargo);
    let retried = fixture.run();
    assert!(retried.status.success(), "{retried:?}");
    assert_eq!(
        Fixture::git_at(&fixture.repo, &["rev-parse", "HEAD"]),
        fixture.tip
    );
    assert!(open_findings(&fixture).is_empty());
}

#[test]
fn receipt_with_a_replaced_binary_is_repaired() {
    let fixture = Fixture::new();
    fixture.checks(Some("success"));
    assert!(fixture.run().status.success());
    let path = fixture.home.join(".local/bin/fixture-bin");
    let previous = fs::read(&path).unwrap();
    write_executable(&path, "#!/bin/sh\nexit 98\n");
    let repaired = fixture.run();
    assert!(repaired.status.success(), "{repaired:?}");
    assert_eq!(fs::read(path).unwrap(), previous);
}

#[test]
fn tracking_ref_advance_after_health_is_a_successful_activation() {
    let fixture = Fixture::new();
    fixture.checks(Some("success"));
    let tree = Fixture::git_at(
        &fixture.repo,
        &["rev-parse", &format!("{}^{{tree}}", fixture.tip)],
    );
    let next = Fixture::git_at(
        &fixture.repo,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit-tree",
            &tree,
            "-p",
            &fixture.tip,
            "-m",
            "next release",
        ],
    );
    fs::write(fixture.home.join("newer-ref"), next).unwrap();
    write_executable(
        fixture.tools.join("fixture-spawn"),
        r#"#!/bin/sh
set -eu
git update-ref refs/remotes/origin/main "$(cat "$HOME/newer-ref")"
"#,
    );
    let advanced = fixture.run();
    assert!(advanced.status.success(), "{advanced:?}");
    assert!(String::from_utf8_lossy(&advanced.stdout).contains(&fixture.tip));
    assert!(open_findings(&fixture).is_empty());
}

#[test]
fn revert_retries_a_command_that_could_not_start() {
    let fixture = Fixture::new();
    fixture.checks(Some("success"));
    fs::write(fixture.home.join("broken"), "").unwrap();
    fs::write(fixture.home.join("remove-gh"), "").unwrap();
    let failure = fixture.run();
    assert_eq!(failure.status.code(), Some(1), "{failure:?}");
    assert!(
        String::from_utf8_lossy(&failure.stderr).contains("could not start the revert request"),
        "{failure:?}"
    );
    assert!(!fixture.home.join("requests").exists());
    fs::rename(fixture.tools.join("gh.saved"), fixture.tools.join("gh")).unwrap();
    fs::remove_file(fixture.home.join("remove-gh")).unwrap();
    assert_eq!(fixture.run().status.code(), Some(1));
    assert_eq!(fixture.run().status.code(), Some(1));
    assert_eq!(
        fs::read_to_string(fixture.home.join("requests")).unwrap(),
        "revert\n"
    );
}

#[test]
fn legacy_schema_hold_is_preserved_without_requesting_a_revert() {
    let fixture = Fixture::new();
    fixture.checks(Some("success"));
    let shared = fixture.shared.join("example~fixture");
    fs::create_dir(&shared).unwrap();
    fs::write(
        shared.join(format!("{}.bad", fixture.tip)),
        "held for Keeper schema change",
    )
    .unwrap();
    let held = fixture.run();
    assert_eq!(held.status.code(), Some(1), "{held:?}");
    assert!(String::from_utf8_lossy(&held.stderr).contains("held this Keeper schema change"));
    assert!(!fixture.home.join("requests").exists());
}

#[test]
fn timer_documentation_only_schedules_the_gated_command() {
    let doc = include_str!("../../../../deploy/systemd/README.md");
    let unit = include_str!("../../../../deploy/systemd/plangraph-host-sync.service");
    assert!(!doc.contains("--refresh-main"));
    assert!(unit.contains("ExecStart=%h/.local/bin/plangraph host-sync run"));
}
