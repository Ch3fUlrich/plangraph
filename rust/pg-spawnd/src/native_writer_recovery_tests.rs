use super::*;

/// Resumed turns refuse linked directories for output and scratch paths.
#[cfg(unix)]
#[test]
fn review_fix_turn_directories_require_real_directories() {
    use std::os::unix::fs::symlink;

    let directory = tempfile::tempdir().unwrap();
    let (mut host, _, _) = super::sandbox_tests::fixture_host(&directory);
    let run = host.record_path.parent().unwrap().to_path_buf();
    fs::create_dir(&run).unwrap();
    let real = run.join("real-directory");
    fs::create_dir(&real).unwrap();
    fs::create_dir(real.join("reports")).unwrap();

    for (field, path) in [
        ("output_directory", run.join("output")),
        ("output_directory", host.cwd.join("reports-alias")),
        ("writer temp directory", run.join("tmp")),
    ] {
        host.brief = if path.starts_with(&host.cwd) {
            "OUTPUT_DIR: reports-alias/reports".into()
        } else {
            "brief".into()
        };
        symlink(&real, &path).unwrap();
        let result = host.writer_command("codex", Some("fixture-session"), &run);
        assert!(
            matches!(result, Err(ref error) if error.contains(field)),
            "{result:?}"
        );
        fs::remove_file(path).unwrap();
    }
}

/// The memory path named in the first turn can be submitted from a clean checkout.
#[cfg(unix)]
#[test]
fn review_fix_native_memory_handoff_preserves_clean_head() {
    const CHILD: &str = "PG_TEST_NATIVE_MEMORY_HANDOFF";
    if std::env::var_os(CHILD).is_none() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("plangraph");
        fs::create_dir(&config).unwrap();
        fs::write(
            config.join("hosts.json"),
            r#"{"public_repos":["plangraph"]}"#,
        )
        .unwrap();
        let cli = root.path().join("og-memory");
        pg_worker_core::executable_test_support::write_private_executable(
            &cli,
            "#!/bin/sh\ncase \"$1\" in\n brief) printf 'OG-MEMORY RECALL fixture\\n';;\n submit) test -s \"$5\" && printf '{\"verified\":1}\\n';;\n *) exit 1;;\nesac\n",
        );
        let mut child = Command::new(std::env::current_exe().unwrap());
        pg_worker_core::git_test_support::configure(&mut child, root.path());
        let output = child
            .args([
                "--exact",
                std::thread::current().name().unwrap(),
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("XDG_CONFIG_HOME", root.path())
            .env(crate::memory_legs::ENV, "on")
            .env("PLANGRAPH_OG_MEMORY_BIN", cli)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        return;
    }
    let directory = tempfile::tempdir().unwrap();
    let (mut host, _, cwd) = super::sandbox_tests::fixture_host(&directory);
    host.repo = directory.path().join("plangraph");
    let run = host.record_path.parent().unwrap();
    fs::create_dir(run).unwrap();
    let file = run.canonicalize().unwrap().join("native-memory.jsonl");
    let brief = host.memory_brief().unwrap();
    assert!(brief.contains(file.to_str().unwrap()), "{brief}");
    assert!(host
        .memory_reminder()
        .unwrap()
        .contains(file.to_str().unwrap()));
    fs::write(&file, "{}\n").unwrap();
    let receipt = host.submit_memory().unwrap();
    assert_eq!(receipt["report"]["verified"], 1, "{receipt}");
    assert!(file.is_file());
    let status = pg_worker_core::git_test_support::command(&cwd)
        .args(["status", "--porcelain", "--untracked-files=all"])
        .output()
        .unwrap();
    assert!(
        status.status.success() && status.stdout.is_empty(),
        "{status:?}"
    );
}

#[test]
fn native_brief_refuses_an_output_declaration_outside_the_run() {
    let directory = tempfile::tempdir().unwrap();
    let (mut host, _, _) = super::sandbox_tests::fixture_host(&directory);
    for field in ["STATUS_FILE", "SLICES_FILE", "OUTPUT_DIR"] {
        let path = directory.path().join("outside").join("artifact");
        let prompt = format!("# Run values\n{field}: `{}`\n", path.display());
        let error = host
            .configure(&json!({"card": {}, "prompt": prompt}))
            .unwrap_err();
        assert!(error.starts_with("output_outside_run:"), "{error}");
        assert!(error.contains(field));
    }
    host.configure(
        &json!({"card": {}, "prompt": "# Run values\nSTATUS_FILE: reviews/status.txt\n"}),
    )
    .unwrap();
}

#[test]
fn native_writer_copies_the_declared_output_out_at_completion() {
    let directory = tempfile::tempdir().unwrap();
    let (mut host, _, _) = super::sandbox_tests::fixture_host(&directory);
    host.state = directory.path().join("state");
    host.record_path = host.state.join("runs/run-output/record.json");
    let run = host.record_path.parent().unwrap();
    fs::create_dir_all(run).unwrap();
    let command = host.writer_command("codex", None, run).unwrap();
    let source = run.join("output");
    let export = run.join("output-export");
    assert_eq!(
        command
            .get_envs()
            .find(|(key, _)| *key == "PLANGRAPH_OUTPUT_DIR")
            .and_then(|(_, value)| value),
        Some(source.as_os_str())
    );
    fs::write(source.join("report.md"), "fixture\n").unwrap();
    native_writer::run_recheck(
        &mut host,
        json!({
            "run_id": "run-output", "run_kind": "native-codex", "writer_fix_round": {"status":"running"}
        }),
    );
    let record = super::commands::read_record(&host.record_path).unwrap();
    assert_eq!(record["output_export"], json!(export));
    assert_eq!(
        fs::read_to_string(export.join("report.md")).unwrap(),
        "fixture\n"
    );
    assert!(source.join("report.md").is_file());
}

#[test]
fn windows_writer_passes_run_local_uv_paths_to_codex() {
    let directory = tempfile::tempdir().unwrap();
    let (host, _, _) = super::sandbox_tests::fixture_host(&directory);
    let run = host.record_path.parent().unwrap();
    fs::create_dir_all(run).unwrap();
    for session in [None, Some("fixture-session")] {
        let command = host
            .writer_command_for_platform("codex", session, run, true)
            .unwrap();
        for (name, relative) in [
            ("UV_CACHE_DIR", "uv-cache"),
            ("UV_PYTHON_INSTALL_DIR", "uv-python"),
        ] {
            let path = run.join(relative);
            assert_eq!(
                command
                    .get_envs()
                    .find(|(key, _)| *key == name)
                    .and_then(|(_, value)| value),
                Some(path.as_os_str())
            );
            assert!(path.is_dir());
        }
    }
    fs::remove_dir(run.join("uv-cache")).unwrap();
    fs::write(run.join("uv-cache"), "blocked").unwrap();
    let error = host
        .writer_command_for_platform("codex", None, run, true)
        .unwrap_err();
    assert!(error.starts_with("preflight_uv: UV_CACHE_DIR:"), "{error}");
}

#[cfg(windows)]
#[test]
#[ignore = "live Windows Codex sandbox and uv installation required"]
fn windows_codex_sandbox_reads_writer_uv_paths() {
    let directory = tempfile::tempdir().unwrap();
    let (host, _, cwd) = super::sandbox_tests::fixture_host(&directory);
    let run = host.record_path.parent().unwrap();
    let writer = host.writer_command("codex", None, run).unwrap();
    let roots = crate::native_writer_sandbox::sandbox_args(&[run.to_path_buf()]).unwrap();
    let output = Command::new("codex")
        .current_dir(cwd)
        .envs(
            writer
                .get_envs()
                .filter_map(|(key, value)| value.map(|value| (key, value))),
        )
        .arg("sandbox")
        .args(roots)
        .args([
            "--",
            "uv",
            "--offline",
            "python",
            "list",
            "--only-installed",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(windows)]
#[test]
#[ignore = "live Windows Codex sandbox required"]
fn windows_codex_sandbox_commits_in_writer_clone() {
    let directory = tempfile::tempdir().unwrap();
    let (_, repo, _) = super::sandbox_tests::fixture_host(&directory);
    let clone = directory.path().join("clone");
    assert!(pg_worker_core::git_test_support::command(directory.path())
        .args(["clone", "-q"])
        .arg(repo)
        .arg(&clone)
        .status()
        .unwrap()
        .success());
    fs::write(clone.join("fixture.txt"), "round output\n").unwrap();
    let dirs = crate::native_writer_sandbox::git_dirs(&clone, None).unwrap();
    let sandbox = crate::native_writer_sandbox::sandbox_args(&dirs).unwrap();
    for args in [
        &["add", "fixture.txt"][..],
        &["commit", "-qm", "writer fixture"],
    ] {
        let mut command = Command::new("codex");
        pg_worker_core::git_test_support::configure(&mut command, &clone);
        let output = command
            .arg("sandbox")
            .args(&sandbox)
            .args(["--", "git"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn failed_dirty_writer_retains_a_patch_and_recovers_only_tracked_edits() {
    check_recovery(false);
}

#[test]
fn failed_writer_recovers_staged_edits_when_worktree_matches_head() {
    check_recovery(true);
}

fn check_recovery(index_only: bool) {
    const FIXTURE: &str = "PG_NATIVE_RECOVERY_FIXTURE";
    let Some(root) = std::env::var_os(FIXTURE) else {
        let root = tempfile::tempdir().unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap());
        pg_worker_core::git_test_support::configure(&mut child, root.path());
        let output = child
            .args(["--exact", std::thread::current().name().unwrap()])
            .env(FIXTURE, root.path())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed; 0 failed"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    };
    let directory = tempfile::tempdir_in(root).unwrap();
    let (mut host, repo, _) = super::sandbox_tests::fixture_host(&directory);
    let state = directory.path().join("state");
    host.record_path = state.join("runs/run-recover/record.json");
    host.state = state;
    fs::create_dir_all(host.record_path.parent().unwrap()).unwrap();
    let cwd = host.record_path.with_file_name("worktree");
    assert!(pg_worker_core::git_test_support::command(&repo)
        .args(["worktree", "add", "-q", "--detach"])
        .arg(&cwd)
        .status()
        .unwrap()
        .success());
    host.cwd = cwd.clone();
    let git = |args: &[&str]| {
        assert!(pg_worker_core::git_test_support::command(&cwd)
            .args(args)
            .status()
            .unwrap()
            .success());
    };
    fs::write(cwd.join("tracked"), "base\n").unwrap();
    git(&["add", "tracked"]);
    git(&["commit", "-qm", "base"]);
    fs::write(cwd.join("tracked"), "recovered\n").unwrap();
    fs::write(cwd.join("added"), "staged\n").unwrap();
    git(&["add", "added"]);
    let tracked = if index_only {
        git(&["add", "tracked"]);
        fs::remove_file(cwd.join("added")).unwrap();
        fs::write(cwd.join("tracked"), "base\n").unwrap();
        "base\n"
    } else {
        "recovered\n"
    };
    fs::write(cwd.join("scratch"), "untracked\n").unwrap();
    let row = json!({
        "run_id": "run-recover", "run_kind": "native-codex", "role": "implement",
        "item_key": "demo:RECOVER", "writer_fix_round": {"status":"running"},
        "tool_path": host.tool_path.clone()
    });
    let record = native_writer::run_recheck(&mut host, row);
    assert_eq!(record["reason"], "uncommitted_edits", "{record}");
    assert_eq!(fs::read_to_string(cwd.join("tracked")).unwrap(), tracked);
    assert!(record["recovery"]["diffstat"]
        .as_str()
        .unwrap()
        .contains("tracked"));
    let patch = Path::new(record["recovery"]["patch"].as_str().unwrap());
    let worktree_patch = fs::read_to_string(patch).unwrap();
    if index_only {
        assert!(worktree_patch.is_empty(), "{worktree_patch}");
        let index_patch = record["recovery"]["index_patch"].as_str().unwrap();
        assert!(fs::read_to_string(index_patch)
            .unwrap()
            .contains("+recovered"));
    } else {
        assert!(worktree_patch.contains("+recovered"));
    }
    let completion = record["status_line"].as_str().unwrap();
    assert_eq!(record["error"], completion);
    assert!(completion.contains(patch.to_str().unwrap()));
    assert!(completion.contains("tracked"));
    assert!(!pg_worker_core::run_finished(&record).unwrap());
    assert!(pg_worker_core::sweep_facts::terminal_run(&host.state, &cwd).is_err());

    let recover = || {
        crate::cli::execute(
            vec!["writer-recover".into(), host.record_path.as_os_str().into()],
            &mut Vec::new(),
            |_| unreachable!(),
        )
    };
    fs::write(cwd.join("tracked"), "additional edit\n").unwrap();
    assert!(recover().unwrap_err().contains("edits changed"));
    fs::write(cwd.join("tracked"), tracked).unwrap();
    recover().unwrap();
    assert_eq!(
        fs::read_to_string(cwd.join("tracked")).unwrap(),
        "recovered\n"
    );
    assert_eq!(fs::read_to_string(cwd.join("added")).unwrap(), "staged\n");
    let status = pg_worker_core::git_test_support::command(&cwd)
        .args(["status", "--porcelain", "--untracked-files=no"])
        .output()
        .unwrap();
    assert!(
        status.status.success() && status.stdout.is_empty(),
        "{status:?}"
    );
    let mut log = pg_worker_core::git_test_support::command(&cwd);
    let log = log
        .args(["log", "-1", "--format=%B", "--name-only"])
        .output()
        .unwrap();
    let log = String::from_utf8(log.stdout).unwrap();
    assert!(log.contains("Plan-Item: demo:RECOVER"));
    assert!(log.contains(&format!(
        "Writer: codex/gpt-6.2-sol-{} run-recover",
        super::WRITER_EFFORT
    )));
    assert!(log.lines().any(|line| line == "tracked"));
    assert!(log.lines().any(|line| line == "added"));
    assert!(!log.lines().any(|line| line == "scratch"));
    assert!(cwd.join("scratch").is_file());
    let recovered = super::commands::read_record(&host.record_path).unwrap();
    assert!(pg_worker_core::run_finished(&recovered).unwrap());
    recover().unwrap();
    let replayed = super::commands::read_record(&host.record_path).unwrap();
    assert_eq!(replayed["recovered_head"], recovered["recovered_head"]);
    pg_worker_core::sweep_facts::terminal_run(&host.state, &cwd).unwrap();
}
