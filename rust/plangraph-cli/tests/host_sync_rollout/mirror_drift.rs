use super::*;

/// Release verification reports registered mirror drift, and rollout leaves local changes intact.
#[test]
fn checkout_release_readback_reports_dirty_detached_and_unregistered_mirrors() {
    let fixture = Fixture::new();
    fixture.checks(Some("success"));
    assert!(fixture.run().status.success());
    let root = fixture.temp.path().join("native-checkouts");
    fs::create_dir(&root).unwrap();
    let origin = fixture.temp.path().join("origin");
    let checkout = |name| {
        Fixture::git_at(&root, &["clone", "-q", origin.to_str().unwrap(), name]);
        let path = root.join(name);
        Fixture::git_at(&path, &["reset", "--keep", &fixture.base]);
        path
    };
    let clean = checkout("clean");
    let detached = checkout("detached");
    Fixture::git_at(&detached, &["checkout", "--detach", &fixture.base]);
    let dirty = checkout("dirty");
    fs::write(dirty.join("untracked"), "keep").unwrap();
    let unregistered = checkout("unregistered");

    let mut config: Value = serde_json::from_slice(&fs::read(&fixture.config).unwrap()).unwrap();
    config["checkout_mirrors"] = json!({
        "clean": {"root": clean},
        "detached": {"root": detached},
        "dirty": {"root": dirty}
    });
    config["checkout_search_dirs"] = json!([root, root]);
    let config = config.to_string();
    fs::write(&fixture.config, &config).unwrap();
    let default = fixture.home.join(".config/plangraph");
    fs::create_dir_all(&default).unwrap();
    fs::write(default.join("host-sync.json"), config).unwrap();

    let check = || {
        fixture.command(&[
            "host-sync",
            "--check-release",
            fixture.repo.to_str().unwrap(),
            "--current",
        ])
    };
    let behind = check();
    assert_eq!(behind.status.code(), Some(1), "{behind:?}");
    assert!(
        String::from_utf8_lossy(&behind.stderr).contains("behind=1"),
        "{behind:?}"
    );

    let run = fixture.run();
    assert_eq!(run.status.code(), Some(1), "{run:?}");
    let errors = String::from_utf8_lossy(&run.stderr);
    assert!(
        errors.contains("detached: detached HEAD") && errors.contains("behind=1"),
        "{run:?}"
    );
    assert!(
        errors.contains("dirty: tracked local changes or untracked files"),
        "{run:?}"
    );
    let output = String::from_utf8_lossy(&run.stdout);
    assert_eq!(
        output.matches("CHECKOUT unregistered ").count(),
        1,
        "{run:?}"
    );
    assert_eq!(Fixture::git_at(&clean, &["rev-parse", "HEAD"]), fixture.tip);
    for path in [&dirty, &detached, &unregistered] {
        assert_eq!(Fixture::git_at(path, &["rev-parse", "HEAD"]), fixture.base);
    }
    assert_eq!(fs::read_to_string(dirty.join("untracked")).unwrap(), "keep");
    assert!(!String::from_utf8_lossy(&fixture.run().stdout).contains("CHECKOUT unregistered "));

    fs::remove_file(dirty.join("untracked")).unwrap();
    Fixture::git_at(&detached, &["checkout", "main"]);
    assert!(fixture.run().status.success());
    assert!(check().status.success());
}
