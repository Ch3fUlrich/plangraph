use super::*;
use pg_worker_core::git_test_support;
use serde_json::Value;

#[test]
fn resumed_push_checks_new_trailers_above_the_remote_destination() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    git(root, &["init", "-q", "--bare", "origin.git"]);
    git(root, &["clone", "-q", "origin.git", "writer"]);
    let cwd = root.join("writer");
    git(&cwd, &["commit", "--allow-empty", "-qm", "base"]);
    let base = git(&cwd, &["rev-parse", "HEAD"]);
    let target = "refs/heads/lane/fixture";
    let tracking = "refs/remotes/origin/lane/fixture";
    let keys = ["demo:ASSIGNED".to_owned()];
    let commit = |key: &str| {
        git(
            &cwd,
            &[
                "commit",
                "--allow-empty",
                "-qm",
                &format!("fixture\n\nPlan-Item: {key}"),
            ],
        );
        git(&cwd, &["rev-parse", "HEAD"])
    };
    let check = |head: &str| {
        run_for_push_with(
            &Gate {
                cwd: &cwd,
                base: &base,
                head,
                keys: &keys,
                words: None,
            },
            Some(target),
            |program| {
                assert_eq!(program, "git");
                git_test_support::command(&cwd)
            },
            |_| Ok(None),
        )
    };

    // Git reports a ref that only shares the requested suffix, even before the lane exists.
    git(
        &cwd,
        &[
            "push",
            "-q",
            "origin",
            &format!("{base}:refs/heads/other/{target}"),
        ],
    );
    let published = commit("demo:OTHER");
    assert!(check(&published)
        .unwrap_err()
        .contains("Plan-Item outside writer brief: demo:OTHER"));
    git(
        &cwd,
        &["push", "-q", "origin", &format!("{published}:{target}")],
    );
    git(&cwd, &["update-ref", tracking, &base]);

    let head = commit("demo:ASSIGNED");
    check(&head).unwrap();
    git(&cwd, &["push", "-q", "origin", &format!("{head}:{target}")]);
    assert_eq!(git(&root.join("origin.git"), &["rev-parse", target]), head);

    let wrong = commit("demo:NEW-OTHER");
    assert!(check(&wrong)
        .unwrap_err()
        .contains("Plan-Item outside writer brief: demo:NEW-OTHER"));
}

/// The policy gate can run even when the Python wrapper cannot use the installed CI CLI.
#[cfg(unix)]
#[test]
fn head_gate_runs_checkout_policy_without_bootstrapping_the_ci_cli() {
    use pg_worker_core::executable_test_support::{write_ready_script, write_script};
    use std::{cell::Cell, fs};

    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path();
    fs::create_dir_all(cwd.join("rust/pg-policy/src")).unwrap();
    fs::create_dir(cwd.join("tools")).unwrap();
    for source in [
        "rust/Cargo.toml",
        "rust/pg-policy/Cargo.toml",
        "rust/pg-policy/src/main.rs",
        pg_worker_core::check_role::CI_POLICY_SOURCE,
    ] {
        fs::create_dir_all(cwd.join(source).parent().unwrap()).unwrap();
        fs::write(cwd.join(source), "").unwrap();
    }
    fs::write(
        cwd.join("tools/check_new_code_lang.py"),
        include_str!("../../../tools/check_new_code_lang.py"),
    )
    .unwrap();
    git(cwd, &["init", "-q"]);
    git(cwd, &["commit", "--allow-empty", "-qm", "base"]);
    let base = git(cwd, &["rev-parse", "HEAD"]);
    let gate = Gate {
        cwd,
        base: &base,
        head: &base,
        keys: &[],
        words: None,
    };
    let stale = write_ready_script(
        cwd,
        "stale-cli",
        "#!/bin/sh\nprintf 'fixture: CI subcommand unavailable\\n' >&2\nexit 47\n",
    );
    let policy = write_ready_script(cwd, "fixture-policy", "#!/bin/sh\nprintf '%s\\n' \"$*\"\n");
    let cargo = write_script(
        cwd,
        "cargo",
        "#!/bin/sh\n[ \"$1\" = 'build' ] || exit 1\nprintf '%s\\n' \"$PG_FIXTURE_BUILD_RECORD\"\n",
    );
    let build_record = serde_json::json!({
        "reason": "compiler-artifact",
        "executable": policy,
        "target": {"name": "pg-policy", "kind": ["bin"]},
    })
    .to_string();
    let sources = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    fs::write(
        cwd.join("tools/check_changelog_docs.py"),
        include_str!("../../../tools/check_changelog_docs.py"),
    )
    .unwrap();
    let pythonpath = std::env::join_paths([sources.join("tools"), sources.join("src")]).unwrap();
    let leases = Cell::new(0);
    let (log, checks) = run_with(
        &gate,
        |program| {
            if program == "cargo" {
                let mut command = Command::new(&cargo);
                command.env("PG_FIXTURE_BUILD_RECORD", &build_record);
                return command;
            }
            if program != "python3" {
                return git_test_support::command(cwd);
            }
            let mut python = crate::test_python::command();
            let (_, path) = python.get_envs().find(|(key, _)| *key == "PATH").unwrap();
            let path = std::env::join_paths(
                std::iter::once(cwd.to_path_buf()).chain(std::env::split_paths(path.unwrap())),
            )
            .unwrap();
            python
                .env("PATH", path)
                .env("PYTHONPATH", &pythonpath)
                .env("PLANGRAPH_CI_BIN", &stale)
                .env_remove("PG_POLICY_BIN");
            python
        },
        |_| {
            leases.set(leases.get() + 1);
            Ok(None)
        },
    )
    .unwrap();
    assert!(
        log.contains(&format!(
            "--test-sources {}",
            cwd.canonicalize().unwrap().display()
        )),
        "{log}"
    );
    assert!(
        log.contains(&format!("--class-search --range {base}")),
        "{log}"
    );
    assert_eq!(leases.get(), 1);
    assert_eq!(checks[0].label, "check-changelog-docs");
    assert_eq!(checks[1].label, "check-new-code-lang");
    let docs_command = format!("--check-changelog-docs --base {base} --head {base}");
    assert!(log.lines().any(|line| line == docs_command), "{log}");
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = git_test_support::command(dir).args(args).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap().trim().into()
}

#[test]
fn head_gate_rejects_plan_item_outside_brief_and_excludes_imported_upstream_commits() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path();
    git(cwd, &["init", "-q"]);
    git(cwd, &["commit", "--allow-empty", "-qm", "base"]);
    let base = git(cwd, &["rev-parse", "HEAD"]);
    git(
        cwd,
        &[
            "commit",
            "--allow-empty",
            "-qm",
            "fixture\n\nPlan-Item: demo:OTHER",
        ],
    );
    let head = git(cwd, &["rev-parse", "HEAD"]);
    let keys = ["demo:ASSIGNED".to_owned()];
    let gate = Gate {
        cwd,
        base: &base,
        head: &head,
        keys: &keys,
        words: None,
    };
    assert!(run(&gate)
        .unwrap_err()
        .contains("Plan-Item outside writer brief: demo:OTHER"));
    git(cwd, &["update-ref", "refs/remotes/origin/main", &head]);
    assert!(run(&gate).is_ok());
}

#[test]
fn head_gate_cli_writes_record_and_returns_nonzero() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path();
    git(cwd, &["init", "-q"]);
    git(cwd, &["commit", "--allow-empty", "-qm", "base"]);
    let base = git(cwd, &["rev-parse", "HEAD"]);
    git(
        cwd,
        &[
            "commit",
            "--allow-empty",
            "-qm",
            "fixture\n\nPlan-Item: demo:OTHER",
        ],
    );
    let head = git(cwd, &["rev-parse", "HEAD"]);
    let brief = cwd.join("brief");
    let record = cwd.join("record");
    std::fs::write(
        &brief,
        "# Items\n\n### demo:ASSIGNED | Fixture\nWhy: fixture\n",
    )
    .unwrap();
    let args = [
        "--worktree",
        cwd.to_str().unwrap(),
        "--base",
        &base,
        "--head",
        &head,
        "--brief",
        brief.to_str().unwrap(),
        "--record",
        record.to_str().unwrap(),
    ]
    .map(str::to_owned);
    let mut output = Vec::new();
    assert_eq!(execute(&args, &mut output).unwrap(), 1);
    let diagnostic: Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(
        diagnostic,
        serde_json::from_slice::<Value>(&std::fs::read(record).unwrap()).unwrap()
    );
    assert_eq!(diagnostic["head"], head);
    assert_eq!(diagnostic["ok"], false);
}

/// The admitted base retains docs obligations even when the default ref has advanced.
#[test]
fn head_gate_checks_stale_docs_map_at_the_admitted_base() {
    let sources = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let built;
    let policy = crate::test_python::cargo_binary("pg-policy");
    let policy = match policy.as_deref() {
        Some(policy) => policy,
        None => {
            built = policy_binary::build(&mut Command::new(env!("CARGO")), &sources)
                .expect("build pg-policy for the temporary repository");
            built.as_ref()
        }
    };
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path();
    let write = |path, contents| std::fs::write(cwd.join(path), contents).unwrap();
    git(cwd, &["init", "-q"]);
    write(".docs-map", "source.txt -> docs/SPAWNER.md\n");
    git(cwd, &["add", "."]);
    git(cwd, &["commit", "-qm", "admitted base"]);
    let base = git(cwd, &["rev-parse", "HEAD"]);
    write(".docs-map", "# retired rule\n");
    git(cwd, &["commit", "-qam", "retire rule"]);
    git(cwd, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    write("source.txt", "changed\n");
    git(cwd, &["add", "source.txt"]);
    git(
        cwd,
        &["commit", "-qm", "change\n\nChangelog: skip (fixture)"],
    );

    std::fs::create_dir(cwd.join("tools")).unwrap();
    write(
        "tools/check_changelog_docs.py",
        include_str!("../../../tools/check_changelog_docs.py"),
    );
    let check = || {
        run_with(
            &Gate {
                cwd,
                base: &base,
                head: &git(cwd, &["rev-parse", "HEAD"]),
                keys: &[],
                words: None,
            },
            |program| {
                if matches!(program, "python3" | "python") {
                    let mut command = crate::test_python::command();
                    command
                        .env_remove("CHANGELOG_BASE")
                        .env("PG_POLICY_BIN", policy);
                    command
                } else {
                    Command::new(program)
                }
            },
            |_| Ok(None),
        )
    };
    let error = check().unwrap_err();
    assert!(
        error.contains("source.txt") && error.contains("docs/SPAWNER.md"),
        "{error}"
    );

    std::fs::create_dir_all(cwd.join("docs/spawner")).unwrap();
    write("docs/spawner/FIXTURE.md", "document the change\n");
    git(cwd, &["add", "docs"]);
    git(cwd, &["commit", "-qm", "document"]);
    assert!(check().is_ok());
}
