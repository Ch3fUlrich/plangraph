//! Destination policy exercised through the real push bridge.
use super::*;

/// The offline bridge returns the Rust refusal alongside trailer violations.
#[test]
fn snapshot_refusal_is_reported_with_remaining_trailer_violations() {
    let f = Fixture::new();
    let repo = f.dir.path();
    let open = repo.join("open heads");
    let exempt = repo.join("exempt");
    fs::write(&open, format!("{}\n", f.part)).unwrap();
    fs::write(&exempt, "").unwrap();
    git(repo, &["commit", "--allow-empty", "-qm", "missing writer"]);
    let head = git(repo, &["rev-parse", "HEAD"]);
    let path = std::env::join_paths(
        std::iter::once(repo.join("bin"))
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let output = test_python::command()
        .current_dir(repo)
        .env("PATH", path)
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/ci_commit_gate.py"))
        .args(["check", "--base", &f.base, "--head", &head, "--exempt"])
        .arg(exempt)
        .arg("--open-heads")
        .arg(open)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("open_pr_merged"), "{output:?}");
    assert!(stdout.contains("Writer"), "{output:?}");
    assert!(!diagnostics(&output).contains("Traceback"));
}

/// Alpha never needs a usable open-PR snapshot.
#[test]
fn pre_push_alpha_skips_gh_entirely() {
    let fixture = Fixture::new();
    for gh in ["#!/bin/sh\nexit 1\n", "#!/bin/sh\nprintf malformed\n"] {
        let output = fixture.check_raw("alpha", &fixture.base, gh, "", true);
        let message = diagnostics(&output);
        assert!(output.status.success(), "{message}");
        assert!(!message.contains("network/gh unavailable"), "{message}");
    }
}

/// The initial writer push trusts the recorded launch base and main, not the remote ref.
#[test]
fn pre_push_writer_uses_launch_base_and_published_main() {
    let f = Fixture::new();
    let repo = f.dir.path();
    git(repo, &["checkout", "-q", "other"]);
    git(
        repo,
        &[
            "commit",
            "-qm",
            "advance\n\nWriter: codex/gpt-test",
            "--allow-empty",
        ],
    );
    let advanced = git(repo, &["rev-parse", "HEAD"]);
    let no_remote_tip = "0".repeat(40);
    let launch = [("PLANGRAPH_WRITER_LAUNCH_BASE", f.part.as_str())];
    let pr_heads = |head| {
        json!([
            pull(1, "part", &f.part, false, None),
            pull(2, "other", head, false, None),
        ])
        .to_string()
    };
    for foreign in [f.other.as_str(), advanced.as_str()] {
        let output = f.check_with_env(
            "codex/batch-fixture",
            &no_remote_tip,
            "#!/bin/sh\nexec cat prs.json\n",
            &pr_heads(foreign),
            true,
            &launch,
        );
        let message = diagnostics(&output);
        assert!(!output.status.success(), "{message}");
        assert!(
            message.contains(&format!("open_pr_merged {}", f.other)),
            "{message}"
        );
        assert!(
            !message.contains(&format!("open_pr_merged {}", f.part)),
            "{message}"
        );
    }

    let output = f.check_with_env(
        "codex/batch-fixture",
        &no_remote_tip,
        "#!/bin/sh\nexec cat prs.json\n",
        "[]",
        true,
        &launch,
    );
    assert!(
        !output.status.success(),
        "an unregistered merged parent is outside the base"
    );

    git(repo, &["update-ref", "refs/remotes/origin/main", &advanced]);
    let output = f.check_with_env(
        "codex/batch-fixture",
        &no_remote_tip,
        "#!/bin/sh\nexec cat prs.json\n",
        &pr_heads(&advanced),
        true,
        &launch,
    );
    assert!(output.status.success(), "{}", diagnostics(&output));
}

/// Both beta destinations require the driver's exact candidate, even with a healthy forge.
#[test]
fn pre_push_beta_consumes_the_exact_admitted_candidate() {
    let fixture = Fixture::new();
    let repo = fixture.dir.path();
    git(
        repo,
        &[
            "remote",
            "add",
            "origin",
            "https://example.invalid/fixture/example",
        ],
    );
    let tree = git(repo, &["rev-parse", &format!("{}^{{tree}}", fixture.head)]);
    let branch = "land/train-fixture";
    let parts = repo.join(".git/plangraph/train-parts");
    let seats = repo.join(".git/plangraph/beta-reviewed-admissions");
    fs::create_dir_all(&parts).unwrap();
    fs::create_dir_all(&seats).unwrap();
    fs::write(
        parts.join(format!("{}.json", fixture.head)),
        json!({
            "train": fixture.head, "heads": [fixture.part, fixture.other],
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        seats.join(format!("{}.json", fixture.head)),
        json!({
            "head": fixture.head, "main": fixture.base, "branch": branch, "pull": 3,
            "parts": [[json!(1), json!(fixture.part)], [json!(2), json!(fixture.other)]],
        })
        .to_string(),
    )
    .unwrap();
    let repository = json!({"full_name": "fixture/example"});
    fs::write(
        repo.join("part-two"),
        json!({
            "number": 2, "state": "open", "head": {"sha": fixture.other},
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        repo.join("train"),
        json!({
            "number": 3, "state": "open",
            "head": {"sha": fixture.head, "ref": branch, "repo": repository},
            "base": {"sha": fixture.base, "ref": "main", "repo": repository},
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        repo.join("main-sha"),
        json!({"object": {"sha": fixture.base}}).to_string(),
    )
    .unwrap();
    fs::write(repo.join("run"), json!({
        "id": 4, "status": "completed", "conclusion": "success", "run_attempt": 1,
        "head_sha": fixture.head, "head_branch": branch, "head_repository": repository,
        "repository": repository, "path": ".github/workflows/tests.yml", "event": "pull_request",
        "pull_requests": [{"number": 3}],
    }).to_string()).unwrap();
    let gh = "#!/bin/sh\ncase \"$*\" in\n      *pulls/1) exec cat prs.json ;;\n      *pulls/2) exec cat part-two ;;\n      *pulls/3) exec cat train ;;\n      *git/ref/heads/main) exec cat main-sha ;;\n      *actions/workflows/tests.yml/runs?*) printf '%s\\n' '{\"workflow_runs\":[]}' ;;\n      *actions/runs/4) exec cat run ;;\n      *statuses*) exec cat statuses ;;\n      *) exit 1 ;;\nesac\n";
    for reference in ["beta", "beta-2"] {
        for (part, status, expected) in [
            (&fixture.part, "success", true),
            (&fixture.other, "success", false),
            (&fixture.part, "pending", false),
        ] {
            fs::write(
                repo.join("statuses"),
                json!([{
                    "context": "ci-full", "creator": {"id": 42}, "state": status,
                    "description": format!("run 4 attempt 1 tree {tree}"),
                }])
                .to_string(),
            )
            .unwrap();
            let row = json!({"number": 1, "state": "open", "head": {"sha": part}}).to_string();
            let output = fixture.check_with_env(
                reference,
                &fixture.base,
                gh,
                &row,
                true,
                &[("PLANGRAPH_CI_APP_ID", "42")],
            );
            assert_eq!(
                output.status.success(),
                expected,
                "{reference}: {}",
                diagnostics(&output)
            );
            assert!(!diagnostics(&output).contains("Traceback"));
        }
    }
}
