use super::*;

/// An expired receipt refuses the first Git step without creating a checkout.
#[test]
fn expired_base_admission_refuses_the_worktree() {
    let dir = tempfile::tempdir().unwrap();
    let host = local_base_fixture(dir.path());
    fs::write(&host.record_path, r#"{"started":1}"#).unwrap();
    assert_eq!(
        host.prepare_at(None).unwrap_err(),
        "base_admission_timeout: validate base ref"
    );
    assert!(!host.cwd.exists());
}

/// Native base admission names an absent upstream independently of a transport failure.
#[test]
fn pin_base_names_missing_origin_main() {
    let dir = tempfile::tempdir().unwrap();
    let host = local_base_fixture(dir.path());
    let pin = "refs/plangraph/native/test/base";
    let admission = super::super::worktree::Admission::new(None);
    git_in(&host.repo, &["remote", "remove", "origin"]);
    assert_eq!(
        host.pin_base(&admission, pin).unwrap_err(),
        "base_stale: no_origin_main"
    );

    let empty = dir.path().join("empty-origin");
    fs::create_dir(&empty).unwrap();
    git_in(&empty, &["init", "-q", "--bare", "--template="]);
    git_in(
        &host.repo,
        &["remote", "add", "origin", empty.to_str().unwrap()],
    );
    assert_eq!(
        host.pin_base(&admission, pin).unwrap_err(),
        "base_stale: no_origin_main"
    );

    git_in(
        &host.repo,
        &["remote", "set-url", "origin", "unreachable-fixture"],
    );
    let error = host.pin_base(&admission, pin).unwrap_err();
    assert!(error.starts_with("command failed"), "{error}");
}
