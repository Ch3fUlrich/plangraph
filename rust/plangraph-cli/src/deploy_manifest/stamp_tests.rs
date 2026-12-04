use super::stamp::ReleaseStamp;
use std::fs;
use std::path::Path;

fn commit(repo: &Path, message: &str) {
    pg_worker_core::git::git(repo, &["add", "."]).unwrap();
    pg_worker_core::git::git(
        repo,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-qm",
            message,
        ],
    )
    .unwrap();
}

#[test]
fn exceptions_only_change_changes_release_stamp() {
    let repo = tempfile::tempdir().unwrap();
    let repo = repo.path();
    pg_worker_core::git::git(repo, &["init", "-q"]).unwrap();
    fs::create_dir(repo.join("rust")).unwrap();
    fs::create_dir(repo.join("deploy")).unwrap();
    fs::write(repo.join("rust/source.rs"), "const VALUE: u8 = 0;").unwrap();
    let manifest = repo.join("deploy/manifest.toml");
    fs::write(&manifest, "# fixture").unwrap();
    commit(repo, "absent exceptions");
    let absent = ReleaseStamp::from_repo(repo).unwrap();
    let exceptions = repo.join("deploy/exceptions.toml");
    fs::write(&exceptions, "").unwrap();
    commit(repo, "empty exceptions");
    let empty = ReleaseStamp::from_repo(repo).unwrap();
    fs::write(&exceptions, "# fixture exception policy").unwrap();
    commit(repo, "changed exceptions");
    let changed = ReleaseStamp::from_repo(repo).unwrap();
    assert_eq!(absent.rust_tree, changed.rust_tree);
    assert_eq!(empty.rust_tree, changed.rust_tree);
    assert_ne!(absent.digest, empty.digest);
    assert_ne!(absent.digest, changed.digest);
    assert_ne!(empty.digest, changed.digest);

    fs::write(&manifest, "# changed fixture").unwrap();
    commit(repo, "changed manifest only");
    let updated_manifest = ReleaseStamp::from_repo(repo).unwrap();
    assert_ne!(updated_manifest.manifest_sha256, changed.manifest_sha256);
    assert_ne!(updated_manifest.digest, changed.digest);

    fs::remove_file(&exceptions).unwrap();
    fs::create_dir(&exceptions).unwrap();
    fs::write(exceptions.join("wrong-type"), "").unwrap();
    commit(repo, "invalid exceptions tree");
    assert!(ReleaseStamp::from_repo(repo)
        .unwrap_err()
        .to_string()
        .contains("deploy/exceptions.toml"));
}
