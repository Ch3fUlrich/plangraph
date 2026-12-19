//! Run the full hook with the CLI installed and a hermetic preflight fixture.
use super::{test_python, write_ready_script, Fixture, Output, Path};
use std::io::Write;
use std::process::Stdio;

/// Prepare a received push record and run the repository's trusted hook.
fn run_hook(fixture: &Fixture, remote_ref: &str, head: &str, extra_env: &[(&str, &str)]) -> Output {
    run_hook_with_remote(fixture, remote_ref, head, &fixture.base, extra_env)
}

/// Use the exact before/after object IDs received by a push.
fn run_hook_with_remote(
    fixture: &Fixture,
    remote_ref: &str,
    head: &str,
    remote: &str,
    extra_env: &[(&str, &str)],
) -> Output {
    let repo = fixture.dir.path();
    let bin = repo.join("bin");
    write_ready_script(&bin, "gh", "#!/bin/sh\nexit 1\n");
    let path = std::env::join_paths(
        std::iter::once(bin).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let hook = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/hooks/pre-push");
    let mut child = test_python::command()
        .current_dir(repo)
        .env_clear()
        .env("PATH", path)
        .env("HOME", repo)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .envs(extra_env.iter().copied())
        .args([
            "-c",
            "import runpy,sys; hook = runpy.run_path(sys.argv[1]); hook['main'].__globals__['hook_checkout_status'] = lambda: 0; raise SystemExit(hook['main']())",
        ])
        .arg(hook)
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(
        child.stdin.take().unwrap(),
        "{remote_ref} {head} {remote_ref} {remote}",
    )
    .unwrap();
    child.wait_with_output().unwrap()
}

/// A lane push that passes the open-PR check still needs its receipt.
#[test]
fn test_the_old_unstamped_flag_no_longer_bypasses_the_receipt() {
    let fixture = Fixture::new();
    let output = run_hook(
        &fixture,
        "refs/heads/lane/topic",
        &fixture.head,
        &[
            ("PG_LANE_PUSH_UNSTAMPED", "1"),
            ("PLANGRAPH_WRITER_LAUNCH_BASE", &fixture.head),
        ],
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("no green fast-checks receipt"), "{stderr}");
}

/// The hook refuses main if preflight is missing or the lane-only skip flag is set.
#[test]
fn test_missing_preflight_main() {
    let fixture = Fixture::new();
    for (env, diagnostic) in [
        (
            &[][..],
            "pre-push: tools/preflight.py missing: push refused",
        ),
        (
            &[("PREFLIGHT_SKIP", "1")][..],
            "pre-push: PREFLIGHT_SKIP=1 is not allowed for refs/heads/main: push refused",
        ),
    ] {
        let output = run_hook(&fixture, "refs/heads/main", &fixture.base, env);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert_eq!(
            stderr.lines().filter(|line| *line == diagnostic).count(),
            1,
            "{stderr}"
        );
    }
}

/// An explicitly empty state-dir setting uses the same local refusal log as an unset one.
#[test]
fn test_refusal_record_treats_an_empty_state_dir_as_unset() {
    let fixture = Fixture::new();
    let output = run_hook(
        &fixture,
        "refs/heads/main",
        &fixture.base,
        &[("PLANGRAPH_STATE_DIR", "")],
    );
    assert_eq!(
        output.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let log = fixture
        .dir
        .path()
        .join(".local/state/plangraph/pre-push-refusals.jsonl");
    assert!(std::fs::read_to_string(log)
        .unwrap()
        .contains("preflight.py missing"));
}

#[path = "preflight_context.rs"]
mod preflight_context;

/// Publish through a temporary bare remote with the trusted hook and a forge double.
pub(super) fn push_through_hook(
    fixture: &Fixture,
    branch: &str,
    previous: &str,
    head: &str,
    prs: Option<&serde_json::Value>,
    train_heads: &[&str],
) -> Output {
    use super::git;
    let repo = fixture.dir.path();
    let bin = repo.join("bin");
    let origin = repo.join("origin.git");
    if !origin.exists() {
        git(repo, &["init", "--bare", origin.to_str().unwrap()]);
        git(repo, &["remote", "add", "origin", origin.to_str().unwrap()]);
    }
    let source = repo.to_str().unwrap();
    git(
        &origin,
        &[
            "fetch",
            "--quiet",
            source,
            &format!("+{}:refs/heads/main", fixture.base),
        ],
    );
    let reference = format!("refs/heads/{branch}");
    if previous == "0".repeat(40) {
        git(&origin, &["update-ref", "-d", &reference]);
    } else {
        git(
            &origin,
            &[
                "fetch",
                "--quiet",
                source,
                &format!("+{previous}:{reference}"),
            ],
        );
    }
    git(repo, &["update-ref", &reference, head]);
    let manifest = repo.join("train.heads");
    std::fs::write(&manifest, train_heads.join("\n")).unwrap();
    write_ready_script(&bin, "cargo", "#!/bin/sh\nexit 99\n");
    let hook_dir = repo.join("hook-bin");
    std::fs::create_dir_all(&hook_dir).unwrap();
    let hook = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/hooks/pre-push");
    write_ready_script(
        &hook_dir,
        "pre-push",
        r#"#!/bin/sh
exec "$FIXTURE_PYTHON" -c "import runpy,sys; hook = runpy.run_path(sys.argv[1]); hook['main'].__globals__['hook_checkout_status'] = lambda: 0; raise SystemExit(hook['main']())" "$FIXTURE_HOOK"
"#,
    );
    if let Some(rows) = prs {
        std::fs::write(repo.join("prs.json"), rows.to_string()).unwrap();
        write_ready_script(
            &bin,
            "gh",
            "#!/bin/sh\ncase \"$1\" in pr) exec cat prs.json;; *) exit 1;; esac\n",
        );
    } else {
        write_ready_script(&bin, "gh", "#!/bin/sh\nexit 1\n");
    }
    let path = std::env::join_paths(
        std::iter::once(bin).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    pg_worker_core::git_test_support::command(repo)
        .env("PATH", path)
        .env("FIXTURE_HOOK", hook)
        .env("FIXTURE_PYTHON", test_python::command().get_program())
        .env("PLANGRAPH_TRAIN_MANIFEST", manifest)
        .args([
            "-c",
            &format!("core.hooksPath={}", hook_dir.display()),
            "push",
            "origin",
            &reference,
        ])
        .output()
        .unwrap()
}

/// Verify exact own-PR plans and the chain validator together on train branch updates.
#[test]
fn test_open_pr_gate_uses_the_pushed_pr_and_its_train_plan() {
    use super::{diagnostics, git, pull};
    use serde_json::json;

    let fixture = Fixture::new();
    let repo = fixture.dir.path();
    let train = "land/train-fixture";
    let body = |number: u64| {
        format!(
            "| Part | PR | Part head | Plan-Item keys | Writers | Part review (family) | Ancestor of train head |\n\
             | --- | --- | --- | --- | --- | --- | --- |\n\
             | part | #{number} | {} | item | writer | pass | yes |", &fixture.part[..8]
        )
    };
    let unnumbered = format!(
        "| Part | Head | Writer (harness) | Review | Keys |\n\
         | --- | --- | --- | --- | --- |\n\
         | part | {} ({}) | writer | pass | item |",
        &fixture.part[..8],
        &fixture.other[..8]
    );
    git(repo, &["checkout", "--detach", &fixture.base]);
    git(repo, &["branch", "retired", &fixture.base]);
    git(repo, &["checkout", "retired"]);
    git(
        repo,
        &[
            "commit",
            "--allow-empty",
            "-qm",
            "Retired part\n\nWriter: codex/gpt-test",
        ],
    );
    let retired = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["checkout", "--detach", &fixture.base]);
    git(
        repo,
        &["merge", "--no-ff", "-m", "Fold retired part", &retired],
    );
    let previous = git(repo, &["rev-parse", "HEAD"]);
    git(
        repo,
        &["merge", "--no-ff", "-m", "Fold first part", &fixture.part],
    );
    let head = git(repo, &["rev-parse", "HEAD"]);
    git(
        repo,
        &[
            "merge",
            "--no-ff",
            "-m",
            "Fold foreign part",
            &fixture.other,
        ],
    );
    let with_foreign = git(repo, &["rev-parse", "HEAD"]);
    for (branch, plan, fork, offline, extra, expected) in [
        (train, body(1), false, false, false, None),
        (train, unnumbered, false, false, false, None),
        (train, body(2), false, false, false, Some(&fixture.part)),
        (
            train,
            format!("\x60\x60\x60\n{}\n\x60\x60\x60", body(1)),
            false,
            false,
            false,
            Some(&fixture.part),
        ),
        (train, body(1), true, false, false, Some(&fixture.part)),
        (train, body(1), false, false, true, Some(&fixture.other)),
        (
            "lane/topic",
            body(1),
            false,
            false,
            false,
            Some(&fixture.part),
        ),
        (train, body(1), false, true, false, None),
    ] {
        let mut rows = vec![
            pull(100, train, &previous, fork, Some(&plan)),
            pull(1, "part", &fixture.part, false, None),
        ];
        let mut heads = vec![retired.as_str(), fixture.part.as_str()];
        if extra {
            rows.push(pull(2, "other", &fixture.other, false, None));
            heads.push(&fixture.other);
        }
        let rows = json!(rows);
        let candidate = if extra { &with_foreign } else { &head };
        let output = push_through_hook(
            &fixture,
            branch,
            &previous,
            candidate,
            (!offline).then_some(&rows),
            &heads,
        );
        let report = diagnostics(&output);
        assert_eq!(output.status.success(), expected.is_none(), "{report}");
        if let Some(sha) = expected {
            assert!(
                report.contains(&format!("open_pr_merged {sha}")),
                "{report}"
            );
        } else {
            assert_eq!(
                report.contains("network/gh unavailable"),
                offline,
                "{report}"
            );
            let origin = repo.join("origin.git");
            assert_eq!(
                git(&origin, &["rev-parse", &format!("refs/heads/{branch}")]),
                *candidate
            );
        }
        if extra {
            assert!(
                !report.contains(&format!("open_pr_merged {}", fixture.part)),
                "{report}"
            );
        }
    }
}
