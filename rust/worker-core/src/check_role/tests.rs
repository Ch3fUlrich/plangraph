use super::*;

const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

#[test]
fn a_check_card_needs_a_full_sha_and_exactly_one_source() {
    let ok = format!(r#"{{"sha":"{SHA}","commands":[["true"]]}}"#);
    assert_eq!(
        CheckRole::parse(&ok).unwrap().source,
        Source::Commands(vec![vec!["true".into()]])
    );
    for bad in [
        r#"{"commands":[["true"]]}"#.to_owned(),
        r#"{"sha":"abc","commands":[["true"]]}"#.to_owned(),
        format!(r#"{{"sha":"{SHA}"}}"#),
        format!(r#"{{"sha":"{SHA}","commands":[],"ci_select":"rust"}}"#),
        format!(r#"{{"sha":"{SHA}","commands":[]}}"#),
        format!(r#"{{"sha":"{SHA}","commands":[[""]]}}"#),
        format!(r#"{{"sha":"{SHA}","commands":[["true"]],"ci_select":"rust"}}"#),
        format!(r#"{{"sha":"{SHA}","ci_select":"unknown"}}"#),
        format!(r#"{{"sha":"{SHA}","commands":[["true"]],"required_clis":["a,b"]}}"#),
    ] {
        assert!(CheckRole::parse(&bad).is_err(), "accepted {bad}");
    }
}

#[test]
fn a_ci_select_class_uses_the_existing_entry_set_selector() {
    let role = CheckRole::parse(&format!(r#"{{"sha":"{SHA}","ci_select":"rust"}}"#)).unwrap();
    let argv = role.commands(Path::new("/repo"), "/venv/python").remove(0);
    assert_eq!(
        argv,
        [
            "/venv/python",
            "tools/ci_select.py",
            "entry-set",
            "--root",
            "/repo",
            "--base",
            "origin/main",
            "--head",
            SHA,
            "--run",
            "--class",
            "rust",
        ]
    );
    let plain = CheckRole::parse(&format!(r#"{{"sha":"{SHA}","ci_select":"entry-set"}}"#)).unwrap();
    assert!(!plain
        .commands(Path::new("/repo"), "python")
        .remove(0)
        .contains(&"--class".to_string()));
    assert_eq!(plain.labels(), vec!["entry-set".to_string()]);
}

#[test]
fn the_plan_runs_the_env_preflight_first_with_exit_20() {
    let role = CheckRole::parse(&format!(
        r#"{{"sha":"{SHA}","commands":[["git","status"],["cargo","test"]],"required_clis":["git","cargo"]}}"#
    ))
    .unwrap();
    let plan = role.plan(Path::new("/repo"), "/venv/python", "plangraph");
    assert_eq!(plan.steps.len(), 3);
    assert_eq!(
        plan.steps[0].argv.as_deref(),
        Some(
            [
                "plangraph",
                "env",
                "check",
                "--repo",
                "/repo",
                "--python",
                "/venv/python",
                "--require",
                "git,cargo",
            ]
            .map(String::from)
            .as_slice()
        )
    );
    assert_eq!(plan.steps[0].fail_code, Some(PREFLIGHT_EXIT));
    assert_eq!(
        plan.steps[1].argv.as_deref().unwrap(),
        ["git".to_owned(), "status".to_owned()].as_slice()
    );
    assert_eq!(plan.steps[2].fail_code, None);
    assert!(plan.steps.iter().all(|step| step.merge_stderr));
    assert_eq!(
        role.labels(),
        vec!["command-1".to_string(), "command-2".to_string()]
    );
}

#[test]
fn the_preflight_requires_git_and_every_command_program_without_a_card_list() {
    let role = CheckRole::parse(&format!(
        r#"{{"sha":"{SHA}","commands":[["cargo","test"],["/abs/tool"],["cargo","fmt"],["pytest"]]}}"#
    ))
    .unwrap();
    assert_eq!(
        role.required(),
        ["git", "cargo", "pytest"].map(String::from)
    );
    let rust = CheckRole::parse(&format!(r#"{{"sha":"{SHA}","ci_select":"rust"}}"#)).unwrap();
    assert_eq!(rust.required(), ["git", "cargo"].map(String::from));
    let python = CheckRole::parse(&format!(r#"{{"sha":"{SHA}","ci_select":"pytest"}}"#)).unwrap();
    assert_eq!(python.required(), ["git".to_owned()]);
}

#[cfg(unix)]
#[test]
fn an_older_sha_is_tested_in_its_own_checkout_and_the_caller_tree_is_left_alone() {
    let (git_repo, first) = crate::testutil::repo();
    crate::testutil::write(git_repo.path(), "README.md", "second\n");
    let second = crate::testutil::commit_all(git_repo.path(), "second");
    let tools = tempfile::tempdir().unwrap();
    let plangraph = executable(tools.path(), "plangraph", "exit 0");
    // The command passes only in a tree of `first`, where README.md still says hello.
    let card = format!(r#"{{"sha":"{first}","commands":[["grep","-qx","hello","README.md"]]}}"#);
    let mut out = Vec::new();
    let code = execute(
        &args(git_repo.path(), &plangraph),
        card.as_bytes(),
        &mut out,
    )
    .unwrap();
    assert_eq!(code, 0, "{}", String::from_utf8_lossy(&out));
    let result = last_json(&out);
    assert_eq!(result["head_sha"], first);
    assert!(crate::fast_check_stamp::green(git_repo.path(), &first));
    assert!(!crate::fast_check_stamp::green(git_repo.path(), &second));
    let git = |args: &[&str]| crate::git::git(git_repo.path(), args).unwrap();
    assert_eq!(git(&["rev-parse", "HEAD"]), second);
    assert_eq!(git(&["status", "--porcelain"]), "");
    let listed = git(&["worktree", "list", "--porcelain"]);
    assert_eq!(listed.matches("worktree ").count(), 1, "{listed}");
}

#[cfg(unix)]
#[test]
fn a_sha_the_target_cannot_resolve_refuses_as_commit_before_any_command() {
    let (git_repo, _) = crate::testutil::repo();
    let tools = tempfile::tempdir().unwrap();
    let plangraph = executable(tools.path(), "plangraph", "exit 0");
    let marker = git_repo.path().join("ran");
    let card = format!(
        r#"{{"sha":"{SHA}","commands":[["touch","{}"]]}}"#,
        marker.display()
    );
    let mut out = Vec::new();
    let code = execute(
        &args(git_repo.path(), &plangraph),
        card.as_bytes(),
        &mut out,
    )
    .unwrap();
    assert_eq!(code, PREFLIGHT_EXIT);
    assert!(!marker.exists(), "no command may run without the commit");
    let result = last_json(&out);
    assert_eq!(result["status"], "refused");
    assert_eq!(result["preflight"], "failed:commit");
    assert!(result["error"].as_str().unwrap().contains(SHA));
}

#[cfg(unix)]
fn args(repo: &Path, plangraph: &str) -> Vec<String> {
    [
        "--repo",
        &repo.display().to_string(),
        "--python",
        "python3",
        "--plangraph",
        plangraph,
    ]
    .map(String::from)
    .to_vec()
}

#[cfg(unix)]
fn last_json(out: &[u8]) -> serde_json::Value {
    let line = out
        .split(|b| *b == b'\n')
        .filter(|l| !l.is_empty())
        .next_back()
        .unwrap();
    serde_json::from_slice(line).unwrap()
}

#[cfg(unix)]
fn executable(dir: &Path, name: &str, body: &str) -> String {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    path.display().to_string()
}

#[cfg(unix)]
#[test]
fn a_passing_preflight_runs_every_command_and_publishes_a_green_receipt() {
    let (git_repo, head) = crate::testutil::repo();
    let tools = tempfile::tempdir().unwrap();
    let plangraph = executable(tools.path(), "plangraph", "exit 0");
    let marker = git_repo.path().join("ran");
    let card = format!(
        r#"{{"sha":"{head}","commands":[["touch","{}"],["true"]]}}"#,
        marker.display()
    );
    let mut out = Vec::new();
    let code = execute(
        &[
            "--repo".into(),
            git_repo.path().display().to_string(),
            "--python".into(),
            "python3".into(),
            "--plangraph".into(),
            plangraph,
        ],
        card.as_bytes(),
        &mut out,
    )
    .unwrap();
    assert_eq!(code, 0);
    assert!(marker.exists(), "commands ran after the preflight");
    let result: serde_json::Value = serde_json::from_slice(
        out.split(|b| *b == b'\n')
            .filter(|l| !l.is_empty())
            .next_back()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(result["run_kind"], "check");
    assert_eq!(result["status"], "completed");
    assert_eq!(result["preflight"], "ok");
    assert_eq!(result["head_sha"], head);
    assert_eq!(result["checks"][0]["label"], "command-1");
    assert!(result["stamp"].is_string());
    assert!(crate::fast_check_stamp::green(git_repo.path(), &head));
}

#[cfg(unix)]
#[test]
fn a_failing_preflight_refuses_before_any_command_and_names_the_check() {
    let (git_repo, head) = crate::testutil::repo();
    let tools = tempfile::tempdir().unwrap();
    let plangraph = executable(
        tools.path(),
        "plangraph",
        "echo 'env check failed: venv: interpreter missing' >&2; exit 20",
    );
    let marker = git_repo.path().join("ran");
    let card = format!(
        r#"{{"sha":"{head}","commands":[["touch","{}"]]}}"#,
        marker.display()
    );
    let mut out = Vec::new();
    let code = execute(
        &[
            "--repo".into(),
            git_repo.path().display().to_string(),
            "--python".into(),
            "python3".into(),
            "--plangraph".into(),
            plangraph,
        ],
        card.as_bytes(),
        &mut out,
    )
    .unwrap();
    assert_eq!(code, PREFLIGHT_EXIT);
    assert!(
        !marker.exists(),
        "no command may run after a refused preflight"
    );
    let result: serde_json::Value = serde_json::from_slice(
        out.split(|b| *b == b'\n')
            .filter(|l| !l.is_empty())
            .next_back()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(result["status"], "refused");
    assert_eq!(result["preflight"], "failed:venv");
    assert!(result["error"].as_str().unwrap().contains("venv"));
    assert!(!crate::fast_check_stamp::green(git_repo.path(), &head));
}

#[cfg(unix)]
#[test]
fn a_red_command_publishes_a_red_receipt_with_its_exit_code() {
    let (git_repo, head) = crate::testutil::repo();
    let tools = tempfile::tempdir().unwrap();
    let plangraph = executable(tools.path(), "plangraph", "exit 0");
    let card = format!(r#"{{"sha":"{head}","commands":[["false"]]}}"#);
    let mut out = Vec::new();
    let code = execute(
        &[
            "--repo".into(),
            git_repo.path().display().to_string(),
            "--python".into(),
            "python3".into(),
            "--plangraph".into(),
            plangraph,
        ],
        card.as_bytes(),
        &mut out,
    )
    .unwrap();
    assert_eq!(code, 1);
    assert!(!crate::fast_check_stamp::green(git_repo.path(), &head));
}
