use super::*;

/// Recreate an interruption between the timer's receipt publication and journal cleanup.
fn interrupted_rollout() -> Fixture {
    let fixture = Fixture::new();
    fixture.checks(Some("success"));
    write_executable(
        fixture.tools.join("systemctl"),
        r#"#!/bin/sh
set -eu
state="$HOME/.local/state/plangraph"
if [ -f "$state/rollout-restore.json" ]; then
  /usr/bin/cp "$state/rollout-restore.json" "$HOME"
  /usr/bin/cp -R "$state/rollout-restore.files" "$HOME"
fi
"#,
    );
    let output = fixture.run();
    assert!(output.status.success(), "{output:?}");
    let state = fixture.home.join(".local/state/plangraph");
    for name in ["rollout-restore.json", "rollout-restore.files"] {
        fs::rename(fixture.home.join(name), state.join(name)).unwrap();
    }
    fs::remove_file(fixture.tools.join("git")).unwrap();
    write_executable(
        fixture.tools.join("git"),
        "#!/bin/sh\nif [ \"$1\" = fetch ]; then echo 'fixture fetch failure' >&2; exit 1; fi\nexec /usr/bin/git \"$@\"\n",
    );
    fixture
}

/// Stop manual refresh at the fetch so the assertions observe only journal recovery.
fn refresh_until_fetch_fails(fixture: &Fixture) {
    let output = fixture.command(&[
        "host-sync",
        "--refresh-main",
        fixture.repo.to_str().unwrap(),
    ]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("fixture fetch failure"),
        "{output:?}"
    );
    assert_journal_retired(fixture);
}

/// A completed recovery removes both the journal and its backup copies.
fn assert_journal_retired(fixture: &Fixture) {
    let state = fixture.home.join(".local/state/plangraph");
    assert!(!state.join("rollout-restore.json").exists());
    assert!(!state.join("rollout-restore.files").exists());
}

/// Model a journal written before refresh and timer activations recorded their origin.
fn make_legacy(fixture: &Fixture) {
    let journal = fixture
        .home
        .join(".local/state/plangraph/rollout-restore.json");
    let mut record: Value = serde_json::from_slice(&fs::read(&journal).unwrap()).unwrap();
    record.as_object_mut().unwrap().remove("completion");
    fs::write(journal, record.to_string()).unwrap();
}

/// Find the shared good receipt written by the fixture's timer policy.
fn receipt(fixture: &Fixture) -> PathBuf {
    fixture
        .shared
        .join("example~fixture")
        .join(format!("{}.first.good", fixture.tip))
}

/// A published rollout survives manual recovery even though the following fetch fails.
#[test]
fn refresh_preserves_a_rollout_with_a_published_receipt() {
    let fixture = interrupted_rollout();
    let installed = fixture.home.join(".local/bin/fixture-bin");
    let contents = fs::read(&installed).unwrap();
    refresh_until_fetch_fails(&fixture);
    assert_eq!(
        Fixture::git_at(&fixture.repo, &["rev-parse", "HEAD"]),
        fixture.tip
    );
    assert_eq!(fs::read(installed).unwrap(), contents);
    assert_eq!(fs::read_to_string(receipt(&fixture)).unwrap(), fixture.tip);
}

/// Journals from older timers can resolve the receipt through the local policy.
#[test]
fn refresh_preserves_a_published_legacy_rollout() {
    let fixture = interrupted_rollout();
    make_legacy(&fixture);
    let policy = fixture.home.join(".config/plangraph/host-sync.json");
    fs::create_dir_all(policy.parent().unwrap()).unwrap();
    fs::write(policy, fs::read(&fixture.config).unwrap()).unwrap();
    refresh_until_fetch_fails(&fixture);
    assert_eq!(
        Fixture::git_at(&fixture.repo, &["rev-parse", "HEAD"]),
        fixture.tip
    );
}

/// An originless journal can restore even when no applicable local policy can be read.
#[test]
fn refresh_restores_legacy_journals_without_usable_policy() {
    for kind in [
        "missing",
        "unreadable",
        "malformed",
        "other checkout",
        "other store",
    ] {
        let fixture = interrupted_rollout();
        make_legacy(&fixture);
        fs::remove_file(receipt(&fixture)).unwrap();
        let policy = fixture.home.join(".config/plangraph/host-sync.json");
        fs::create_dir_all(policy.parent().unwrap()).unwrap();
        match kind {
            "missing" => (),
            "unreadable" => fs::create_dir(&policy).unwrap(),
            "malformed" => fs::write(&policy, "{").unwrap(),
            _ => {
                let mut config: Value =
                    serde_json::from_slice(&fs::read(&fixture.config).unwrap()).unwrap();
                if kind == "other checkout" {
                    config["repo"] = json!(fixture.temp.path());
                } else {
                    config["shared_state"] = json!(fixture.temp.path().join("unavailable"));
                }
                fs::write(&policy, config.to_string()).unwrap();
            }
        }
        refresh_until_fetch_fails(&fixture);
        assert_restored(&fixture);
    }
}

/// An inaccessible receipt path does not block rolling back a pending activation.
#[test]
fn refresh_restores_when_the_recorded_receipt_is_unavailable() {
    for unreadable in [false, true] {
        let fixture = interrupted_rollout();
        let path = receipt(&fixture);
        fs::remove_file(&path).unwrap();
        if unreadable {
            fs::create_dir(&path).unwrap();
        } else {
            fs::rename(
                path.parent().unwrap(),
                fixture.temp.path().join("unavailable"),
            )
            .unwrap();
        }
        refresh_until_fetch_fails(&fixture);
        assert_restored(&fixture);
    }
}

/// Timer recovery can restore with an unreadable legacy receipt or an unavailable store.
#[test]
fn timer_restores_when_publication_evidence_is_unavailable() {
    for legacy in [false, true] {
        let fixture = interrupted_rollout();
        let path = receipt(&fixture);
        fs::remove_file(&path).unwrap();
        if legacy {
            make_legacy(&fixture);
            fs::create_dir(&path).unwrap();
        } else {
            fs::rename(&fixture.shared, fixture.temp.path().join("unavailable")).unwrap();
        }
        let preview = fixture.command(&[
            "host-sync",
            "run",
            "--dry-run",
            fixture.config.to_str().unwrap(),
        ]);
        assert_eq!(preview.status.code(), Some(1), "{preview:?}");
        assert!(
            String::from_utf8_lossy(&preview.stdout)
                .contains("PLAN recovery restore checkout and files"),
            "{preview:?}"
        );
        assert_eq!(
            Fixture::git_at(&fixture.repo, &["rev-parse", "HEAD"]),
            fixture.tip
        );

        let output = fixture.run();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert_journal_retired(&fixture);
        assert_restored(&fixture);
    }
}

/// An absent or mismatched receipt leaves the previous release to restore.
#[test]
fn refresh_restores_a_rollout_without_a_matching_receipt() {
    for mismatched in [false, true] {
        let fixture = interrupted_rollout();
        if mismatched {
            fs::write(receipt(&fixture), &fixture.base).unwrap();
        } else {
            fs::remove_file(receipt(&fixture)).unwrap();
        }
        refresh_until_fetch_fails(&fixture);
        assert_restored(&fixture);
    }
}

/// Verify rollback restored the checkout and removed the uncommitted release binary.
fn assert_restored(fixture: &Fixture) {
    assert_eq!(
        Fixture::git_at(&fixture.repo, &["rev-parse", "HEAD"]),
        fixture.base
    );
    assert!(!fixture.home.join(".local/bin/fixture-bin").exists());
}
