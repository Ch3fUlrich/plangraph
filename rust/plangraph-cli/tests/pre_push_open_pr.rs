#![cfg(unix)]

#[path = "pre_push_open_pr/full_hook.rs"]
mod full_hook;
#[path = "pre_push_open_pr/policy.rs"]
mod policy;
#[path = "../../test_support/python.rs"]
mod test_python;

use pg_worker_core::executable_test_support::write_ready_script;
use serde_json::json;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::process::Output;

/// Run Git with fixture-only identity and settings.
fn git(dir: &Path, args: &[&str]) -> String {
    let output = pg_worker_core::git_test_support::command(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().into()
}

/// Drive the installed hook's commit gate with a local PR snapshot and real merge ancestry.
struct Fixture {
    dir: tempfile::TempDir,
    head: String,
    base: String,
    part: String,
    other: String,
}

impl Fixture {
    /// Build independent parents of an octopus merge.
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        git(repo, &["init", "-q", "-b", "main"]);
        git(repo, &["commit", "-qm", "base", "--allow-empty"]);
        let base = git(repo, &["rev-parse", "HEAD"]);
        git(repo, &["update-ref", "refs/remotes/origin/main", &base]);
        for name in ["part", "other"] {
            git(repo, &["checkout", "-qb", name, &base]);
            fs::write(repo.join(name), name).unwrap();
            git(repo, &["add", name]);
            git(repo, &["commit", "-qm", "part\n\nWriter: codex/gpt-test"]);
        }
        let part = git(repo, &["rev-parse", "part"]);
        let other = git(repo, &["rev-parse", "other"]);
        git(repo, &["checkout", "-q", "main"]);
        git(
            repo,
            &["merge", "-q", "--no-ff", "-m", "merge", "part", "other"],
        );
        let head = git(repo, &["rev-parse", "HEAD"]);
        let bin = repo.join("bin");
        fs::create_dir(&bin).unwrap();
        symlink(env!("CARGO_BIN_EXE_plangraph"), bin.join("plangraph")).unwrap();
        Self {
            dir,
            head,
            base,
            part,
            other,
        }
    }

    /// Exercise the actual Python bridge without invoking unrelated push stages.
    fn check(&self, name: &str, remote: &str, prs: serde_json::Value) -> Output {
        self.check_raw(
            name,
            remote,
            "#!/bin/sh\nexec cat prs.json\n",
            &prs.to_string(),
            true,
        )
    }

    /// Exercise the bridge with controlled command status and response bytes.
    fn check_raw(&self, name: &str, remote: &str, gh: &str, response: &str, query: bool) -> Output {
        self.check_with_env(name, remote, gh, response, query, &[])
    }

    /// Run the hook with the same launch information the writer driver supplies.
    fn check_with_env(
        &self,
        name: &str,
        remote: &str,
        gh: &str,
        response: &str,
        query: bool,
        env: &[(&str, &str)],
    ) -> Output {
        let repo = self.dir.path();
        let bin = repo.join("bin");
        fs::write(repo.join("prs.json"), response).unwrap();
        write_ready_script(&bin, "gh", gh);
        let path = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        )))
        .unwrap();
        test_python::command()
            .current_dir(repo)
            .env("PATH", path)
            .env_remove("PLANGRAPH_WRITER_LAUNCH_BASE")
            .envs(env.iter().copied())
            .args(["-c", "import runpy,sys; raise SystemExit(runpy.run_path(sys.argv[1])['commit_gate'](*sys.argv[2:5], open_prs=sys.argv[5]=='yes'))"])
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/hooks/pre-push"))
            .args([self.head.as_str(), &format!("refs/heads/{name}"), remote, if query { "yes" } else { "no" }])
            .output().unwrap()
    }
}

/// Git forwards both streams from the hook to its caller.
fn diagnostics(output: &Output) -> String {
    String::from_utf8_lossy(&[output.stdout.as_slice(), output.stderr.as_slice()].concat())
        .into_owned()
}

/// Use the same open PR and merge for all destination refs.
#[test]
fn pre_push_open_train_head_depends_on_destination() {
    let fixture = Fixture::new();
    let prs = json!([{"number": 1, "headRefName": "open-train", "headRefOid": fixture.part,
        "isCrossRepository": false, "body": null}]);
    for target in ["alpha", "beta", "beta-2", "feature", "beta-20"] {
        let output = fixture.check(target, &fixture.base, prs.clone());
        let accepted = output.status.success();
        let output = diagnostics(&output);
        let allowed = target == "alpha";
        assert_eq!(accepted, allowed, "{target}: {output}");
        match target {
            "alpha" => assert!(!output.contains("open_pr_merged"), "{output}"),
            "beta" | "beta-2" => assert!(
                output.contains(&format!(
                    "beta candidate {} lacks frozen train admission",
                    fixture.head
                )),
                "{output}"
            ),
            _ => assert!(
                output.contains(&format!("open_pr_merged {}", fixture.part)),
                "{output}"
            ),
        }
    }
}

/// Build a snapshot row as emitted by gh.
fn pull(
    number: u64,
    branch: &str,
    sha: &str,
    cross: bool,
    body: Option<&str>,
) -> serde_json::Value {
    json!({"number": number, "headRefName": branch, "headRefOid": sha,
        "isCrossRepository": cross, "body": body})
}

/// An exact own PR can name folded parts. A wrong PR, fork or fenced table cannot.
#[test]
fn pre_push_reads_only_the_own_pr_plan() {
    let fixture = Fixture::new();
    let train = "land/train-fixture";
    let plan = |number| {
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
    for (body, fork, foreign, target, refused) in [
        (plan(1), false, false, train, None),
        (unnumbered, false, false, train, None),
        (plan(2), false, false, train, Some(&fixture.part)),
        (
            format!("```text\n{}\n```", plan(1)),
            false,
            false,
            train,
            Some(&fixture.part),
        ),
        (plan(1), false, true, train, Some(&fixture.other)),
        (plan(1), true, false, train, Some(&fixture.part)),
        (plan(1), false, false, "lane/topic", Some(&fixture.part)),
    ] {
        let mut prs = vec![
            pull(100, train, &fixture.other, fork, Some(&body)),
            pull(1, "part", &fixture.part, false, None),
        ];
        if foreign {
            prs.push(pull(3, "other", &fixture.other, false, None));
        } else if target != train {
            // No exact own PR for this ref. Use the base as the unrelated row.
            prs[0]["headRefOid"] = json!(fixture.base);
        }
        let output = fixture.check(target, &fixture.other, json!(prs));
        let accepted = output.status.success();
        let output = diagnostics(&output);
        assert_eq!(accepted, refused.is_none(), "{output}");
        if let Some(sha) = refused {
            assert!(
                output.contains(&format!("open_pr_merged {sha}")),
                "{output}"
            );
        }
        if foreign {
            assert!(
                !output.contains(&format!("open_pr_merged {}", fixture.part)),
                "{output}"
            );
        }
    }
    let output = fixture.check(
        train,
        &fixture.part,
        json!([pull(100, train, &fixture.part, false, None),]),
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let output = fixture.check(
        train,
        &fixture.part,
        json!([pull(100, train, &fixture.part, true, None),]),
    );
    assert!(!output.status.success());
}

/// Built batch records authorize the exact PR and head, including after a PR opens.
#[test]
fn pre_push_batch_folded_heads_are_exact() {
    let fixture = Fixture::new();
    let repo = fixture.dir.path();
    let branch = "batch/folded";
    let state_dir = repo.join(".git/merge-batch");
    fs::create_dir(&state_dir).unwrap();
    let state = state_dir.join("folded.json");
    fs::write(
        &state,
        json!({
            "branch": branch, "status": "built", "merged": [{"pr": 1, "head": fixture.part}],
        })
        .to_string(),
    )
    .unwrap();
    let older = pull(1, "part", &fixture.part, false, None);
    for (prs, refused) in [
        (json!([older]), None),
        (
            json!([older, pull(2, "other", &fixture.other, false, None)]),
            Some(&fixture.other),
        ),
        (
            json!([older, pull(3, "same", &fixture.part, false, None)]),
            Some(&fixture.part),
        ),
    ] {
        let no_remote = "0".repeat(40);
        let output = full_hook::push_through_hook(
            &fixture,
            branch,
            &no_remote,
            &fixture.head,
            Some(&prs),
            &[],
        );
        let accepted = output.status.success();
        let output = diagnostics(&output);
        assert_eq!(accepted, refused.is_none(), "{output}");
        if let Some(sha) = refused {
            assert!(
                output.contains(&format!("open_pr_merged {sha}")),
                "{output}"
            );
        }
    }
    git(repo, &["checkout", "-q", "part"]);
    git(
        repo,
        &[
            "commit",
            "-qm",
            "move\n\nWriter: codex/gpt-test",
            "--allow-empty",
        ],
    );
    let advanced = git(repo, &["rev-parse", "HEAD"]);
    let no_remote = "0".repeat(40);
    let rows = json!([pull(1, "part", &advanced, false, None)]);
    let output = full_hook::push_through_hook(
        &fixture,
        branch,
        &no_remote,
        &fixture.head,
        Some(&rows),
        &[],
    );
    assert!(!output.status.success());
    assert!(diagnostics(&output).contains(&format!("open_pr_merged {}", fixture.part)));
    fs::remove_file(state).unwrap();
    let body = format!(
        "| PR | Plan-Item | Head | Merge | Title |\n\
         | --- | --- | --- | --- | --- |\n\
         | #1 | ITEM | {} | merge | title |",
        &fixture.part[..8]
    );
    let rows = json!([older, pull(100, branch, &fixture.base, false, Some(&body))]);
    let output = full_hook::push_through_hook(
        &fixture,
        branch,
        &fixture.base,
        &fixture.head,
        Some(&rows),
        &[],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Only the open-PR part is skipped offline or on an initial manifest train push.
#[test]
fn prepush_only_skips_the_network_part_when_offline() {
    let mut fixture = Fixture::new();
    let output = fixture.check_raw("feature", &fixture.base, "#!/bin/sh\nexit 1\n", "", true);
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr)
        .contains("open PR merge check skipped (network/gh unavailable)"));
    for response in ["malformed", r#"[{"headRefOid": "bad"}]"#] {
        let output = fixture.check_raw(
            "feature",
            &fixture.base,
            "#!/bin/sh\nexec cat prs.json\n",
            response,
            true,
        );
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("invalid open PR response"));
    }
    let output = fixture.check_raw(
        "land/train-fixture",
        &fixture.base,
        "#!/bin/sh\nexec cat prs.json\n",
        "malformed",
        false,
    );
    assert!(output.status.success());
    assert!(!String::from_utf8_lossy(&output.stderr).contains("invalid open PR response"));

    let repo = fixture.dir.path();
    git(repo, &["commit", "--allow-empty", "-qm", "missing writer"]);
    fixture.head = git(repo, &["rev-parse", "HEAD"]);
    let output = fixture.check_raw(
        "feature",
        &fixture.base,
        "#!/bin/sh\n[ \"$#\" -eq 0 ] || touch gh-called\nexit 1\n",
        "",
        true,
    );
    assert!(!output.status.success());
    assert!(diagnostics(&output).contains("missing Writer"));
    assert!(!repo.join("gh-called").exists());
}
