#![cfg(unix)]

use std::{fs, path::Path, process::Command};

#[path = "host_sync_release/refresh_main.rs"]
mod refresh_main;
#[path = "host_sync_release/restart_plan.rs"]
mod restart_plan;

#[test]
fn release_install_publishes_only_selected_artifact_records() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path();
    let repo = home.join("repo");
    let tools = home.join("tools");
    let bin = home.join(".local/bin");
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    };
    fs::create_dir_all(repo.join("rust")).unwrap();
    fs::create_dir_all(repo.join("deploy")).unwrap();
    git(&["init", "-q"]);
    fs::write(repo.join("rust/test.rs"), "// before\n").unwrap();
    fs::write(repo.join("deploy/manifest.toml"), "# fixture manifest\n").unwrap();
    git(&["add", "rust", "deploy"]);
    git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "commit",
        "-qm",
        "before",
    ]);
    let base = git(&["rev-parse", "HEAD"]);
    let before = git(&["rev-parse", "HEAD:rust"]);
    git(&["update-ref", "refs/remotes/origin/main", &base]);
    fs::write(repo.join("rust/test.rs"), "// after\n").unwrap();
    git(&["add", "rust"]);
    git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "commit",
        "-qm",
        "after",
    ]);

    let stamp = home.join(".local/state/plangraph/release-built-tree");
    fs::create_dir_all(stamp.parent().unwrap()).unwrap();
    fs::write(&stamp, before).unwrap();
    let cargo = tools.join("cargo");
    fs::create_dir_all(&tools).unwrap();
    // Use small artifacts so the fleet readback's production deadline measures its own work.
    // The installed CLI wrapper still executes the real check-chain command below.
    pg_worker_core::executable_test_support::write_executable(
        &cargo,
        r#"#!/bin/sh
set -eu
if [ "$1" = metadata ]; then
  cat "$FIXTURE_METADATA"
  exit 0
fi
mkdir -p "$CARGO_TARGET_DIR/release"
while [ "$#" -gt 0 ]; do
  if [ "$1" = --bin ]; then
    shift
    artifact="$CARGO_TARGET_DIR/release/$1"
    if [ "$1" = plangraph ]; then
      printf '#!/bin/sh\nexec "$FIXTURE_RELEASE_CLI" "$@"\n' > "$artifact"
    else
      printf '#!/bin/sh\nexit 0\n# %s\n' "$1" > "$artifact"
    fi
    chmod +x "$artifact"
  fi
  shift
done
"#,
    );
    // The install plan comes from the workspace's cargo metadata: a crate that marks itself
    // (pg-telemetry here) is installed with no change to the installer.
    let metadata = home.join("metadata.json");
    let package = |name: &str, bins: &[&str], mark: &str, list: &[&str]| {
        let targets: Vec<_> = bins
            .iter()
            .map(|bin| serde_json::json!({"name": bin, "kind": ["bin"]}))
            .collect();
        serde_json::json!({
            "name": name,
            "targets": targets,
            "metadata": {"plangraph": {mark: list}},
        })
    };
    fs::write(
        &metadata,
        serde_json::json!({"packages": [
            package("pg-spawnd", &["pg-spawnd", "ci-temporal"], "host-binaries", &["pg-spawnd"]),
            package("plangraph-cli", &["plangraph", "host-sync"], "host-binaries", &["plangraph"]),
            package("pg-worker-core", &["pg-disk-hygiene", "turn-budget-hook", "unit-breaker"], "host-binaries", &["pg-disk-hygiene", "turn-budget-hook"]),
            package("pg-telemetry", &["pg-telemetry"], "host-binaries", &["pg-telemetry"]),
            package("pg-keeper-backup", &["pg-keeper-backup"], "optional-host-binaries", &["pg-keeper-backup"]),
        ]})
        .to_string(),
    )
    .unwrap();
    let target = home.join("fixture-artifacts");
    let path = std::env::join_paths([
        bin.as_path(),
        tools.as_path(),
        Path::new("/usr/bin"),
        Path::new("/bin"),
    ])
    .unwrap();
    let run_mode = |mode: &str, options: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_host-sync"))
            .env_clear()
            .env("HOME", home)
            .env("PATH", &path)
            .env("PLANGRAPH_CARGO_TARGET_DIR", &target)
            .env("CARGO_TARGET_DIR", &target)
            .env("FIXTURE_METADATA", &metadata)
            .arg(mode)
            .arg(&repo)
            .args(options)
            .output()
            .unwrap()
    };
    let run = |options: &[&str]| run_mode("--install-release", options);
    let check_release = |head: &str, options: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_plangraph"))
            .arg("host-sync")
            .env_clear()
            .env("HOME", home)
            .env("PATH", "/usr/bin:/bin")
            .arg("--check-release")
            .arg(&repo)
            .arg(head)
            .args(options)
            .output()
            .unwrap()
    };
    let head = git(&["rev-parse", "HEAD"]);
    assert_eq!(check_release(&head, &[]).status.code(), Some(1));

    let config = home.join(".config/plangraph");
    fs::create_dir_all(&config).unwrap();
    std::os::unix::fs::symlink(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../src"),
        repo.join("src"),
    )
    .unwrap();
    let host = |id, transport| {
        serde_json::json!({
            "id": id, "aliases": [], "transport": transport, "os": "linux",
            "state_dir": home.join("state"),
            "caps": {"max_runs": 1, "max_writers": 1, "max_seats": 1,
                     "max_sessions": 1, "mem_floor_mb": 1},
            "warmup": {"warmup_s": 1, "ramp_mb": {}}, "session_mb": 1, "roles": ["orchestrate"],
            "repos": {"plangraph": {"root": repo, "worktrees_root": home.join("lanes"),
                                  "remote": "origin", "import_roots": [], "cache_env": {}}}
        })
    };
    let mut guest = host("guest", "ssh");
    guest["ssh_target"] = "windows-hop".into();
    guest["wsl_distro"] = "Ubuntu".into();
    guest["caps"]["mem_floor_mb"] = 4096.into();
    fs::write(
        config.join("hosts.json"),
        serde_json::json!({"version":1,"self":"fixture-current","hosts":[host("fixture-current", "local"), guest]}).to_string(),
    ).unwrap();
    let stale = || {
        fs::write(
            config.join("ps-hosts.json"),
            r#"{"hosts":[{"name":"guest","target":"windows-hop","win_src":"C:/old/src"}]}"#,
        )
        .unwrap()
    };
    let assert_projections = || {
        let read = |name| {
            serde_json::from_slice::<serde_json::Value>(&fs::read(config.join(name)).unwrap())
                .unwrap()
        };
        let ps = read("ps-hosts.json");
        assert_eq!(ps["hosts"][0]["wsl_distro"], "Ubuntu");
        assert!(ps["hosts"][0].get("win_src").is_none());
        assert_eq!(
            read("overflow-hosts.json")["hosts"]["guest"]["wsl_distro"],
            "Ubuntu"
        );
    };
    stale();
    let output = run(&[]);
    assert!(
        output.status.success(),
        "Disk quota exceeded indicates a host scratch quota fault: {output:?}"
    );
    assert_projections();
    assert!(bin.join("pg-spawnd").is_file());
    assert!(bin.join("pg-disk-hygiene").is_file());
    assert!(bin.join("pg-telemetry").is_file());
    assert!(String::from_utf8_lossy(&output.stdout).contains("RELEASE INSTALLED"));
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("\nsite-check: unmanaged="),
        "{output:?}"
    );
    assert!(!bin.join("unit-breaker").exists());
    assert_eq!(
        fs::read_to_string(&stamp).unwrap().trim(),
        git(&["rev-parse", "HEAD:rust"])
    );
    stale();
    assert!(String::from_utf8_lossy(&run(&[]).stdout).contains("SAME"));
    assert_projections();

    let checked = check_release(&head, &[]);
    assert!(checked.status.success(), "{checked:?}");
    let receipt: serde_json::Value = serde_json::from_slice(&checked.stdout).unwrap();
    assert_eq!(receipt["status"], "current");
    assert_eq!(receipt["head"], head);
    assert_eq!(receipt["rust_tree"], git(&["rev-parse", "HEAD:rust"]));
    assert_eq!(receipt["binaries"].as_object().unwrap().len(), 5);
    assert_eq!(receipt["binaries"]["pg-spawnd"].as_str().unwrap().len(), 64);
    let current = check_release("--current", &[]);
    assert!(current.status.success(), "{current:?}");
    let current: serde_json::Value = serde_json::from_slice(&current.stdout).unwrap();
    assert_eq!(current["build_head"], head);
    assert_eq!(current["binaries"], receipt["binaries"]);
    let roster = config.join("release-hosts.json");
    fs::write(
        &roster,
        serde_json::json!({
            "version": 1, "self": "fixture-current",
            "hosts": [host("fixture-current", "local"), host("fixture-missing", "keeper")]
        })
        .to_string(),
    )
    .unwrap();
    let fleet = refresh_main::read_fleet(home, &roster);
    assert_eq!(fleet["fixture-current"]["revision"], head);
    assert_eq!(fleet["fixture-current"]["binaries"], receipt["binaries"]);
    assert!(fleet.as_object().unwrap().contains_key("fixture-missing"));
    assert!(fleet["fixture-missing"].is_null());
    restart_plan::verify(home, &repo, &stamp, &head, &base);
    let read_records = |stamp: &Path| {
        serde_json::from_slice::<serde_json::Value>(
            &fs::read(stamp.with_extension("json")).unwrap(),
        )
        .unwrap()
    };
    let records = read_records(&stamp);
    assert_eq!(records["binaries"].as_object().unwrap().len(), 5);
    for name in receipt["binaries"].as_object().unwrap().keys() {
        assert_eq!(
            records["binaries"][name]["sha256"],
            receipt["binaries"][name]
        );
        assert_eq!(
            records["binaries"][name]["release_stamp"]
                .as_str()
                .unwrap()
                .len(),
            64
        );
    }
    assert!(records["binaries"].get("pg-keeper-backup").is_none());

    let artifact = bin.join("pg-telemetry");
    fs::write(&artifact, "replacement").unwrap();
    let mismatch = check_release(&head, &[]);
    assert_eq!(mismatch.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&mismatch.stderr).contains("pg-telemetry"));
    assert_eq!(check_release("--current", &[]).status.code(), Some(1));
    let repaired = run(&[]);
    assert!(repaired.status.success(), "{repaired:?}");
    assert!(String::from_utf8_lossy(&repaired.stdout).contains("RELEASE INSTALLED"));
    assert!(check_release(&head, &[]).status.success());
    assert_eq!(check_release(&base, &[]).status.code(), Some(1));

    // A legacy stamp with the right tree does not attest existing destination bytes.
    let legacy = serde_json::json!({
        "schema": 1, "build_head": head, "rust_tree": git(&["rev-parse", "HEAD:rust"]),
        "binaries": receipt["binaries"],
    });
    fs::write(stamp.with_extension("json"), legacy.to_string()).unwrap();
    fs::write(&artifact, "unverified legacy executable").unwrap();
    assert_eq!(check_release(&head, &[]).status.code(), Some(1));
    let migrated = run(&[]);
    assert!(migrated.status.success(), "{migrated:?}");
    assert!(String::from_utf8_lossy(&migrated.stdout).contains("RELEASE INSTALLED"));
    assert!(check_release(&head, &[]).status.success());

    let lock = pg_worker_core::lockfile::try_lock(&stamp.with_file_name("release-install.lock"))
        .unwrap()
        .unwrap();
    let busy = check_release(&head, &[]);
    assert_eq!(busy.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&busy.stderr).contains("release install"));
    drop(lock);

    let backup = bin.join("pg-keeper-backup");
    assert!(!backup.exists());
    let output = run(&["--with-keeper-backup"]);
    assert!(output.status.success(), "{output:?}");
    assert!(backup.is_file());
    assert!(String::from_utf8_lossy(&run(&["--with-keeper-backup"]).stdout).contains("SAME"));
    let checked = check_release(&head, &["--with-keeper-backup"]);
    assert!(checked.status.success(), "{checked:?}");
    let receipt: serde_json::Value = serde_json::from_slice(&checked.stdout).unwrap();
    assert!(receipt["binaries"]["pg-keeper-backup"].is_string());
    let records = read_records(&stamp.with_file_name("release-keeper-built-tree"));
    assert_eq!(
        records["binaries"]["pg-keeper-backup"]["sha256"],
        receipt["binaries"]["pg-keeper-backup"]
    );

    let heads = repo.join(".git/plangraph/train-manifests/land/train-fixture.heads");
    let part = git(&["rev-parse", "HEAD"]);
    let tree = git(&["rev-parse", "HEAD^{tree}"]);
    let tip = git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "commit-tree",
        &tree,
        "-p",
        &base,
        "-p",
        &part,
        "-m",
        "Integrate Rust change",
    ]);
    fs::create_dir_all(heads.parent().unwrap()).unwrap();
    fs::write(&heads, format!("{part}\n")).unwrap();
    git(&["update-ref", "refs/heads/land/train-fixture", &tip]);
    let check = Command::new("/bin/sh")
        .env("PATH", &path)
        .env("FIXTURE_RELEASE_CLI", env!("CARGO_BIN_EXE_plangraph"))
        .args([
            "-c",
            "exec plangraph land-train check-chain --repo \"$1\" --head \"$2\" --heads \"$3\"",
            "fixture",
        ])
        .arg(&repo)
        .arg(tip)
        .arg(&heads)
        .output()
        .unwrap();
    assert!(check.status.success(), "{check:?}");

    // The timer can advance Git without rebuilding when the Rust tree is unchanged.
    let documentation = "release-fixture-notes.md";
    fs::write(repo.join(documentation), "Documentation").unwrap();
    git(&["add", documentation]);
    git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "commit",
        "-qm",
        "docs only",
    ]);
    let current = git(&["rev-parse", "HEAD"]);
    let checked = check_release(&current, &[]);
    assert!(checked.status.success(), "{checked:?}");
    let receipt: serde_json::Value = serde_json::from_slice(&checked.stdout).unwrap();
    assert_eq!(receipt["head"], current);
    assert_eq!(receipt["build_head"], head);
    refresh_main::verify_activation(home, &roster, &stamp, &run, &head, &current);
    let checked = check_release(&current, &[]);
    assert!(checked.status.success(), "{checked:?}");
    let updated: serde_json::Value = serde_json::from_slice(&checked.stdout).unwrap();
    assert_eq!(updated["build_head"], head);
    assert_eq!(updated["installed_at_ms"], receipt["installed_at_ms"]);
    assert_eq!(check_release(&head, &[]).status.code(), Some(1));
    refresh_main::verify(home, &tools, &git, &run_mode, &head, &current, &receipt);
}

#[test]
fn a_host_binaries_mark_of_the_wrong_type_fails_the_install_before_any_build() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path();
    let repo = home.join("repo");
    let tools = home.join("tools");
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    };
    fs::create_dir_all(repo.join("rust")).unwrap();
    fs::create_dir_all(repo.join("deploy")).unwrap();
    git(&["init", "-q"]);
    fs::write(repo.join("rust/test.rs"), "// x\n").unwrap();
    fs::write(repo.join("deploy/manifest.toml"), "# fixture manifest\n").unwrap();
    git(&["add", "rust", "deploy"]);
    git(&["commit", "-qm", "x"]);
    fs::create_dir_all(&tools).unwrap();
    // The fake cargo answers metadata only; a build would write this marker.
    pg_worker_core::executable_test_support::write_executable(
        tools.join("cargo"),
        "#!/bin/sh\nif [ \"$1\" = metadata ]; then cat \"$FIXTURE_METADATA\"; exit 0; fi\ntouch \"$HOME/built\"\n",
    );
    let metadata = home.join("metadata.json");
    fs::write(
        &metadata,
        serde_json::json!({"packages": [{
            "name": "pg-telemetry",
            "targets": [{"name": "pg-telemetry", "kind": ["bin"]}],
            "metadata": {"plangraph": {"host-binaries": "pg-telemetry"}},
        }]})
        .to_string(),
    )
    .unwrap();
    let path =
        std::env::join_paths([tools.as_path(), Path::new("/usr/bin"), Path::new("/bin")]).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_host-sync"))
        .env_clear()
        .env("HOME", home)
        .env("PATH", &path)
        .env("CARGO_TARGET_DIR", home.join("target"))
        .env("FIXTURE_METADATA", &metadata)
        .arg("--install-release")
        .arg(&repo)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("host-binaries must be a list"), "{stderr}");
    assert!(!home.join("built").exists());
    assert!(!home.join(".local/bin/pg-telemetry").exists());
}
