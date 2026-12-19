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

/// A concurrent fetch updates main before the timer's fetch can lock it.
#[test]
fn timer_reuses_the_concurrent_fetch_and_reports_the_installed_tip() {
    let fixture = Fixture::new();
    fixture.checks(Some("success"));
    Fixture::git_at(
        &fixture.repo,
        &["update-ref", "refs/remotes/origin/main", &fixture.base],
    );
    fs::write(fixture.home.join("newer-ref"), &fixture.tip).unwrap();
    let git = fixture.tools.join("git");
    fs::remove_file(&git).unwrap();
    write_executable(
        git,
        r#"#!/bin/sh
set -eu
if [ "$1" = fetch ]; then
  printf 'fetch\n' >> "$HOME/fetches"
  /usr/bin/git update-ref refs/remotes/origin/main "$(cat "$HOME/newer-ref")"
  echo 'error: cannot lock ref refs/remotes/origin/main: is at new but expected old' >&2
  exit 1
fi
exec /usr/bin/git "$@"
"#,
    );
    let installed = fixture.run();
    assert!(installed.status.success(), "{installed:?}");
    assert_eq!(
        fs::read_to_string(fixture.home.join("fetches")).unwrap(),
        "fetch\n"
    );
    assert_eq!(
        Fixture::git_at(&fixture.repo, &["rev-parse", "HEAD"]),
        fixture.tip
    );
    let tree = Fixture::git_at(
        &fixture.repo,
        &["rev-parse", &format!("{}:rust", fixture.tip)],
    );
    let summary = format!("at {} installed {tree}", fixture.tip);
    let stdout = String::from_utf8_lossy(&installed.stdout);
    assert!(
        stdout
            .lines()
            .filter(|line| line.starts_with("at "))
            .eq([summary.as_str()]),
        "{stdout}"
    );
}

#[test]
fn tracking_ref_advance_after_health_is_a_successful_activation() {
    let fixture = Fixture::new();
    fixture.checks(Some("success"));
    let next = next_release(&fixture);
    fs::write(fixture.home.join("newer-ref"), &next).unwrap();
    write_executable(
        fixture.tools.join("fixture-spawn"),
        r#"#!/bin/sh
set -eu
git update-ref refs/remotes/origin/main "$(cat "$HOME/newer-ref")"
"#,
    );
    assert_activation_detects_drift(&fixture, &next);
}

/// Track the approved revision through the entire mirror sync before reporting the host current.
#[test]
fn tracking_ref_advance_during_mirror_sync_is_reported() {
    let fixture = Fixture::new();
    fixture.checks(Some("success"));
    let next = next_release(&fixture);
    fs::write(fixture.home.join("newer-ref"), &next).unwrap();
    Fixture::git_at(fixture.temp.path(), &["clone", "-q", "origin", "mirror"]);
    let mirror = fixture.temp.path().join("mirror");
    Fixture::git_at(&mirror, &["reset", "--keep", &fixture.base]);
    let mirror_git = fixture.tools.join("mirror-git");
    write_executable(
        &mirror_git,
        r#"#!/bin/sh
set -eu
/usr/bin/git "$@"
if [ "$1" = merge ]; then
  /usr/bin/git -C "$HOME/../repo" update-ref refs/remotes/origin/main "$(cat "$HOME/newer-ref")"
fi
"#,
    );
    let mut config: Value = serde_json::from_slice(&fs::read(&fixture.config).unwrap()).unwrap();
    config["checkout_mirrors"] = json!({"windows-native": {"root": mirror, "git": mirror_git}});
    fs::write(&fixture.config, config.to_string()).unwrap();

    assert_activation_detects_drift(&fixture, &next);
    assert_eq!(
        Fixture::git_at(&mirror, &["rev-parse", "HEAD"]),
        fixture.tip
    );
}

/// Create a newer release object without changing the test origin's approved tip.
fn next_release(fixture: &Fixture) -> String {
    let tree = Fixture::git_at(
        &fixture.repo,
        &["rev-parse", &format!("{}^{{tree}}", fixture.tip)],
    );
    Fixture::git_at(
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
    )
}

/// A changed tracking ref leaves the verified release receipt while surfacing stale readback.
fn assert_activation_detects_drift(fixture: &Fixture, next: &str) {
    let advanced = fixture.run();
    assert_eq!(advanced.status.code(), Some(1), "{advanced:?}");
    let stderr = String::from_utf8_lossy(&advanced.stderr);
    assert!(stderr.contains("origin/main advanced"), "{stderr}");
    assert!(stderr.contains(&next[..12]), "{stderr}");
    assert!(!String::from_utf8_lossy(&advanced.stdout).contains(" installed "));
    let shared = fixture.shared.join("example~fixture");
    let receipt = shared.join(format!("{}.first.good", fixture.tip));
    assert_eq!(fs::read_to_string(receipt).unwrap(), fixture.tip);
    assert!(!shared.join(format!("{}.bad", fixture.tip)).exists());
    assert!(!fixture.home.join("requests").exists());
    let findings = open_findings(fixture);
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(findings[0]["evidence"]["step"], "freshness");
}

#[test]
fn revert_retries_a_command_that_could_not_start() {
    let fixture = super::first_cycle::known_good_fixture();
    fixture.checks(Some("success"));
    fs::write(fixture.home.join("broken"), "").unwrap();
    fs::write(fixture.home.join("remove-gh"), "").unwrap();
    assert_eq!(fixture.run().status.code(), Some(1));
    assert!(!fixture.home.join("requests").exists());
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
