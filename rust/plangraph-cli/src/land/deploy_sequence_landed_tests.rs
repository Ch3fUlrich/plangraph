use super::*;
use std::process::Command;

/// Exercise a real local Git operation with the same author flags on either landing path.
fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(repo)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{args:?} {output:?}");
    String::from_utf8_lossy(&output.stdout).trim().into()
}

/// Rehearse a train whose landing SHA is only known after the pre-merge steps run.
fn exercise(strategy: &str) {
    let fixture = Fixture::new();
    let repo = &fixture.tree;
    git(repo, &["init", "-qb", "main"]);
    git(repo, &["commit", "--allow-empty", "-qm", "base"]);
    let base = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["switch", "-qc", "train"]);
    git(repo, &["commit", "--allow-empty", "-qm", "part"]);
    let train = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["switch", "-q", "main"]);
    Fixture::write_fixture_token(&fixture.token, &train, FAKE_HOSTS, 43);
    let mut before = fixture.unadmitted(&train).with_run_token(&fixture.token);
    before.authority = super::super::Authority::fixture(&fixture.trust);
    let mut fake = Fake::default();
    apply(&before, &mut fake, Step::HoldTimers).unwrap();
    apply(&before, &mut fake, Step::Backups).unwrap();
    assert_eq!(git(repo, &["rev-parse", "HEAD"]), base);

    git(repo, &["merge", strategy, "--no-edit", "train"]);
    let landed = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["update-ref", "refs/remotes/origin/main", &landed]);
    assert_eq!(train == landed, strategy == "--ff-only");
    Fixture::write_fixture_token(&fixture.other_token, &landed, FAKE_HOSTS, 43);
    let mut after = fixture
        .unadmitted(&train)
        .with_run_token(&fixture.other_token)
        .with_landed_revision(repo, &base, &landed);
    after.authority = super::super::Authority::fixture(&fixture.trust);
    fake.complete
        .insert((Step::VerifyMerge, Host::Controller, Direction::Forward));
    git(repo, &["update-ref", "refs/remotes/origin/main", &base]);
    assert!(matches!(
        apply(&after, &mut fake, Step::VerifyMerge),
        Err(Fault::Refused(reason)) if reason.contains("origin/main differs")
    ));
    git(repo, &["update-ref", "refs/remotes/origin/main", &landed]);
    apply(&after, &mut fake, Step::VerifyMerge).unwrap();
    assert_eq!(
        after.status().unwrap().state(Step::VerifyMerge),
        State::Done
    );
    assert_eq!(after.status().unwrap().state(Step::Backups), State::Done);
    assert!(matches!(
        apply(&before, &mut fake, Step::FixHostSync),
        Err(Fault::Refused(_))
    ));
}

#[test]
fn existing_pre_merge_steps_authorize_step_three_after_an_actual_merge_commit() {
    exercise("--no-ff");
}

#[test]
fn existing_pre_merge_steps_authorize_step_three_after_an_actual_fast_forward() {
    exercise("--ff-only");
}
