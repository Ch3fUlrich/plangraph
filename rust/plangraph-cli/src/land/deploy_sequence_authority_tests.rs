use super::*;
use std::os::unix::fs::{symlink, PermissionsExt};

fn refused_without_host_calls(seq: &Sequence<'_>, path: &Path) {
    let mut fake = Fake::default();
    for request in [
        Request::apply(Step::HoldTimers),
        Request::resume(Step::HoldTimers),
        Request::rollback(Step::HoldTimers),
    ] {
        assert!(matches!(
            seq.execute(&mut fake, request),
            Err(Fault::Refused(_))
        ));
        assert!(fake.calls.is_empty());
    }
    assert!(!path.exists());
    assert!(!path.with_file_name("journal.json.plangraph-lock").exists());
}

#[test]
fn rollout_contract_a30_apply_without_an_explicit_token_never_reaches_the_executor() {
    let fixture = Fixture::new();
    let mut seq = fixture.unadmitted(REV);
    seq.authority = super::super::Authority::fixture(&fixture.trust);
    refused_without_host_calls(&seq, &fixture.journal);
}

#[test]
fn rollout_contract_a30_fixture_grant_without_explicit_fixture_authority_is_refused() {
    let fixture = Fixture::new();
    let seq = fixture.unadmitted(REV).with_run_token(&fixture.token);
    refused_without_host_calls(&seq, &fixture.journal);
}

#[test]
fn rollout_contract_a30_missing_executor_environment_never_admits_apply() {
    let (_, module) = module_path!().split_once("::").unwrap();
    let target = format!(
        "{module}::rollout_contract_a30_fixture_grant_without_explicit_fixture_authority_is_refused"
    );
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .env_clear()
        .args(["--exact", target.as_str()])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("1 passed"),
        "{output:?}"
    );
}

#[test]
fn rollout_contract_a30_misplaced_symlink_and_in_tree_authority_refuse_before_any_callback() {
    let fixture = Fixture::new();
    let misplaced = fixture.tree.join("fixture.json");
    Fixture::write_fixture_token(&misplaced, REV, FAKE_HOSTS, 43);
    let seq = fixture.sequence(REV).with_run_token(&misplaced);
    refused_without_host_calls(&seq, &fixture.journal);

    let mut seq = fixture.sequence(REV).with_run_token(&misplaced);
    seq.authority = super::super::Authority::fixture(&fixture.tree);
    refused_without_host_calls(&seq, &fixture.journal);

    let linked = fixture.trust.join("symlink.json");
    symlink(&fixture.token, &linked).unwrap();
    refused_without_host_calls(
        &fixture.sequence(REV).with_run_token(&linked),
        &fixture.journal,
    );
    let missing = fixture.trust.join("missing.json");
    refused_without_host_calls(
        &fixture.sequence(REV).with_run_token(&missing),
        &fixture.journal,
    );
}

#[test]
fn rollout_contract_a30_refuses_invalid_grants() {
    let fixture = Fixture::new();
    let seq = fixture.sequence(REV).with_run_token(&fixture.other_token);
    refused_without_host_calls(&seq, &fixture.journal);

    let seq = fixture.sequence(REV);
    Fixture::write_fixture_token(&fixture.token, REV, FAKE_HOSTS, 42);
    refused_without_host_calls(&seq, &fixture.journal);
    Fixture::write_fixture_token(
        &fixture.token,
        REV,
        ["other.invalid", "build.invalid", "workstation.invalid"],
        43,
    );
    refused_without_host_calls(&seq, &fixture.journal);

    Fixture::write_fixture_token(&fixture.token, REV, FAKE_HOSTS, 43);
    fs::set_permissions(&fixture.token, fs::Permissions::from_mode(0o666)).unwrap();
    refused_without_host_calls(&seq, &fixture.journal);

    fs::set_permissions(&fixture.token, fs::Permissions::from_mode(0o600)).unwrap();
    let mut fake = Fake::default();
    assert!(apply(&seq, &mut fake, Step::HoldTimers).is_ok());
    assert!(!fake.calls.is_empty());
}
