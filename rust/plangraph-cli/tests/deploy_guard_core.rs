use plangraph_cli::deploy_manifest::{
    fleet_view::{fleet_view, Candidate, LEDGER_MAX_AGE_SECONDS},
    guard::check,
    ledger::{Ledger, Pins},
};
use serde_json::json;

#[test]
fn guard_fixture_uses_the_shared_classified_view() {
    let mut registry = pg_worker_core::hosts::HostRegistry::from_json_str(include_str!(
        "../../../docs/schemas/examples/hosts.example.json"
    ))
    .unwrap();
    registry.hosts.truncate(1);
    let pins = Pins {
        manifest_sha256: "a".repeat(64),
        release_stamp: "b".repeat(64),
    };
    let now = 1_798_496_000;
    let ledger: Ledger = serde_json::from_value(json!({
        "schema":1, "host":"code", "written_at":now, "pins":pins,
        "rows":[{"key":"unit:sample","state":"live","reason":""}]
    }))
    .unwrap();
    let candidates = [Candidate {
        name: "code.json",
        ledger: &ledger,
    }];
    let view = fleet_view(&registry, "plangraph", &pins, now, &candidates).unwrap();
    assert!(check(Some(&view), &[], now).is_empty());

    let later = now + LEDGER_MAX_AGE_SECONDS + 1;
    let view = fleet_view(&registry, "plangraph", &pins, later, &candidates).unwrap();
    let findings = check(Some(&view), &[], later);
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].code, "deploy_ledger_stale");
    assert!(findings[0].detail.contains("code"));
}

#[cfg(unix)]
#[test]
fn deploy_guard_refresh_reads_a_production_status_ledger() {
    use std::{env, fs, path::Path, process::Command};

    use pg_worker_core::{executable_test_support::write_executable, git_test_support};
    use plangraph_cli::deploy_manifest::{
        live::Live,
        stamp::{sha256_file, ReleaseStamp},
    };

    let fixture = tempfile::tempdir().unwrap();
    let home = fixture.path();
    let repo = home.join("repo");
    fs::create_dir_all(repo.join("deploy")).unwrap();
    fs::create_dir_all(repo.join("rust/fixture-tool")).unwrap();
    fs::write(
        repo.join("deploy/manifest.toml"),
        "[[binary]]\npackage = 'fixture-tool'\nbin = 'fixture-tool'\nhosts = ['worker']\nfirst_run = 'fixture-tool --version'\n",
    )
    .unwrap();
    fs::write(
        repo.join("rust/fixture-tool/Cargo.toml"),
        "[package]\nname = 'fixture-tool'\n[package.metadata.plangraph]\nhost-binaries = ['fixture-tool']\n",
    )
    .unwrap();
    for args in [
        &["init", "-q"][..],
        &["add", "deploy", "rust"],
        &["commit", "-qm", "fixture release"],
    ] {
        let output = git_test_support::command(&repo)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }

    let release = ReleaseStamp::from_repo(&repo).unwrap();
    let instance = home.join(".local/bin/fixture-tool");
    fs::create_dir_all(instance.parent().unwrap()).unwrap();
    write_executable(&instance, "fixture artifact");
    let state = home.join(".local/state/plangraph");
    fs::create_dir_all(&state).unwrap();
    fs::File::create(state.join("release-install.lock")).unwrap();
    fs::write(
        state.join("release-built-tree.json"),
        json!({
            "schema": 2,
            "build_head": release.head,
            "rust_tree": release.rust_tree,
            "binaries": {"fixture-tool": {
                "sha256": sha256_file(&instance).unwrap(), "release_stamp": release.digest
            }}
        })
        .to_string(),
    )
    .unwrap();

    let config = home.join(".config/plangraph");
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("hosts.json"),
        json!({
            "version": 1,
            "self": "fixture",
            "hosts": [{
                "id": "fixture", "aliases": [], "os": "linux", "transport": "local",
                "state_dir": state,
                "caps": {"max_runs": 1, "max_writers": 1, "max_seats": 1,
                         "max_sessions": 1, "mem_floor_mb": 1},
                "warmup": {"warmup_s": 1, "ramp_mb": {}},
                "session_mb": 1, "roles": ["implement"],
                "repos": {"plangraph": {
                    "root": repo, "worktrees_root": home.join("lanes"), "remote": "origin",
                    "import_roots": [], "cache_env": {}
                }}
            }]
        })
        .to_string(),
    )
    .unwrap();

    let bin = Path::new(env!("CARGO_BIN_EXE_plangraph"));
    let bin_dir = instance.parent().unwrap();
    std::os::unix::fs::symlink(bin, bin_dir.join("plangraph")).unwrap();
    let path = env::join_paths(
        std::iter::once(bin_dir.to_owned())
            .chain(env::split_paths(&env::var_os("PATH").unwrap_or_default())),
    )
    .unwrap();
    let run = |args: &[&str]| {
        let mut cmd = Command::new(bin);
        cmd.env_clear();
        git_test_support::configure(&mut cmd, &repo);
        cmd.env("HOME", home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_STATE_HOME", home.join(".local/state"))
            .env("PATH", &path)
            .env("PG_HOST_ROLES", "worker")
            .args(args)
            .output()
            .unwrap()
    };
    let status = run(&["deploy-status", "--json"]);
    assert!(status.status.success(), "{status:?}");
    let mut ledger: Ledger = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(ledger.rows.len(), 1, "{ledger:?}");
    assert_eq!(ledger.rows[0].entry.state, Live::Live);
    let guard = || {
        run(&[
            "land-train",
            "deploy-guard",
            "--repo",
            repo.to_str().unwrap(),
            "--refresh",
            "yes",
        ])
    };
    let allowed = guard();
    assert!(allowed.status.success(), "{allowed:?}");
    assert!(String::from_utf8_lossy(&allowed.stdout).starts_with("DEPLOY-LIVE "));

    // The status writer carries forward the age of a continuously stale entry.
    fs::remove_file(instance).unwrap();
    ledger.rows[0].entry.state = Live::Stale;
    ledger.rows[0].not_live_since = Some(ledger.written_at - 86_401);
    fs::write(
        state.join("deploy-ledgers/fixture.json"),
        serde_json::to_vec(&ledger).unwrap(),
    )
    .unwrap();
    let refused = guard();
    assert_eq!(refused.status.code(), Some(3), "{refused:?}");
    assert!(
        String::from_utf8_lossy(&refused.stderr)
            .contains("deploy_not_live: fixture binary:fixture-tool/fixture-tool"),
        "{refused:?}"
    );
}
