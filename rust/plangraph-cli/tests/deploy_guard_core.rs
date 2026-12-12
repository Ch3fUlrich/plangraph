use plangraph_cli::deploy_manifest::{
    fleet_view::{fleet_view, Candidate, LEDGER_MAX_AGE_SECONDS},
    guard::check,
    ledger::{Ledger, Pins},
};
use serde_json::json;

#[cfg(unix)]
#[path = "../../test_support/python.rs"]
mod test_python;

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
    assert_landing_modes_refuse_overdue_release(home, &repo, &release.head, &path);
}

/// Drive the batch land entry point with a green forge fixture and the real overdue ledger.
#[cfg(unix)]
fn assert_landing_modes_refuse_overdue_release(
    home: &std::path::Path,
    repo: &std::path::Path,
    base: &str,
    path: &std::ffi::OsStr,
) {
    use pg_worker_core::{executable_test_support::write_executable, git_test_support};
    use std::{env, fs, path::Path};

    let git = |args: &[&str]| {
        let output = git_test_support::command(repo).args(args).output().unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    let tree = git(&["rev-parse", "HEAD^{tree}"]);
    let mut head = base.to_owned();
    let parts: Vec<_> = (1..=2)
        .map(|pr| {
            let key = format!("plangraph:PART-{pr}");
            let part = git(&[
                "commit-tree",
                &tree,
                "-p",
                base,
                "-m",
                "part",
                "-m",
                &format!("Plan-Item: {key}"),
            ]);
            head = git(&[
                "commit-tree",
                &tree,
                "-p",
                &head,
                "-p",
                &part,
                "-m",
                "merge part",
                "-m",
                &format!("Land-Base: {base}"),
            ]);
            json!({"pr": pr, "head": part, "merge": head, "items": [key]})
        })
        .collect();
    git(&["update-ref", "refs/heads/main", base]);

    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let git_dir = repo.join(".git");
    let batch_dir = git_dir.join("merge-batch");
    fs::create_dir_all(&batch_dir).unwrap();
    let forge = home.join("forge");
    fs::create_dir_all(&forge).unwrap();
    write_executable(
        forge.join("gh"),
        include_str!("../../../tests/merge_batch_gh_stub.py"),
    );
    let matrix: std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>> =
        toml::from_str(include_str!("../../../deploy/ci-watch/matrix.toml")).unwrap();
    let jobs: Vec<_> = matrix["hosted"]
        .iter()
        .map(|(name, suite)| {
            let step = match suite.as_str() {
                "python" => Some("pytest (affected_tests.py run)"),
                "postgres" => Some(
                    "pytest (affected_tests.py run, contract suite + keeper storage tests on Postgres)",
                ),
                _ => None,
            };
            let steps: Vec<_> = step
                .into_iter()
                .map(|name| json!({"name": name, "status": "completed", "conclusion": "success"}))
                .collect();
            json!({"name": name, "status": "completed", "conclusion": "success", "steps": steps})
        })
        .collect();
    fs::write(
        forge.join("state.json"),
        json!({
            "repo": "example/repo", "origin": git_dir,
            "prs": {"100": {
                "number": 100, "title": "train", "state": "OPEN", "headRefOid": head,
                "headRefName": "batch/fixture", "baseRefName": "main", "isDraft": false,
                "statusCheckRollup": [{"conclusion": "SUCCESS"}]
            }},
            "checks": {"100": [{"name": "ci-gate", "bucket": "pass"}]},
            "run_jobs": {"100": jobs}
        })
        .to_string(),
    )
    .unwrap();
    let approval = home.join("approval");
    fs::write(
        &approval,
        format!("APPROVED-BY: fixture\nHEAD: {head}\nVERDICT: PASS\n"),
    )
    .unwrap();

    let tool_path =
        env::join_paths(std::iter::once(forge.clone()).chain(env::split_paths(path))).unwrap();
    for mode in ["train-pr-merge", "tested-ff"] {
        fs::write(
            batch_dir.join("fixture.json"),
            json!({
                "name": "fixture", "repo": "example/repo", "pr": 100, "status": "pushed",
                "base": "main", "base_head": base, "head": head, "branch": "batch/fixture",
                "worktree": repo, "merged": parts, "landing_attempt": {"head": head, "mode": mode}
            })
            .to_string(),
        )
        .unwrap();
        let mut python = test_python::command();
        python.env_clear();
        git_test_support::configure(&mut python, repo);
        let output = python
            .env("HOME", home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_STATE_HOME", home.join(".local/state"))
            .env("PATH", &tool_path)
            .env("PYTHONPATH", source.join("src"))
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", "remote.origin.url")
            .env("GIT_CONFIG_VALUE_0", repo)
            .env("GH_STUB_DIR", &forge)
            .env("PG_HOST_ROLES", "worker")
            .env("PG_MERGE_CLOSE_REQUIRE_SEATS", "off")
            .args([
                source.join("tools/merge_batch.py").as_os_str(),
                "land".as_ref(),
            ])
            .args(["--name", "fixture", "--batch-pr", "100", "--approval"])
            .arg(&approval)
            .args(["--wait", "0"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{mode}: {output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("deploy_not_live: fixture binary:fixture-tool/fixture-tool"),
            "{mode}: {stderr}"
        );
        assert_eq!(git(&["rev-parse", "refs/heads/main"]), base, "{mode}");
    }
    let calls = fs::read_to_string(forge.join("calls.jsonl")).unwrap();
    assert!(!calls.contains("\"pr\", \"merge\""), "{calls}");
}
