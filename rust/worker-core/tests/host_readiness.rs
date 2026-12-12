use pg_worker_core::host_readiness::{check, Config, Probe, Runner};
use std::{io, path::Path};

struct Fake {
    fail: Option<Probe>,
    calls: Vec<Probe>,
}
impl Runner for Fake {
    fn probe(&mut self, probe: Probe, _: &Path, _: &str) -> io::Result<()> {
        self.calls.push(probe);
        if self.fail == Some(probe) {
            Err(io::Error::other("injected failure"))
        } else {
            Ok(())
        }
    }
}
fn config() -> Config {
    Config {
        sandbox: "workspace-write".into(),
        project_trusted: true,
        hooks_trusted: true,
        update_prompt_disabled: true,
        mem_available_mb: Some(16000),
        min_mem_mb: 3000,
    }
}
#[test]
fn prepared_host_ready_without_a_model_call() {
    let tmp = tempfile::tempdir().unwrap();
    let mut runner = Fake {
        fail: None,
        calls: vec![],
    };
    let report = check(&config(), tmp.path(), &mut runner);
    assert!(report.errors.is_empty() && report.sandbox_status.sandbox_ok);
    assert_eq!(
        runner.calls,
        [Probe::Version, Probe::Login, Probe::Sandbox, Probe::Commit]
    );
}
#[test]
fn reproduces_sandbox_start_and_git_read_only_failures() {
    let tmp = tempfile::tempdir().unwrap();
    for probe in [Probe::Sandbox, Probe::Commit] {
        let mut runner = Fake {
            fail: Some(probe),
            calls: vec![],
        };
        let report = check(&config(), tmp.path(), &mut runner);
        if probe == Probe::Sandbox {
            assert!(report.errors.is_empty());
            let refusal = report.sandbox_status.refusal().unwrap();
            assert!(refusal.starts_with("sandbox_unavailable: injected failure"));
            assert!(!runner.calls.contains(&Probe::Commit));
        } else {
            assert_eq!(report.errors, ["scratch worktree commit failed"]);
            assert!(report.sandbox_status.sandbox_ok);
        }
    }
}
#[test]
fn prompts_login_version_and_memory_are_independent_failures() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cfg = config();
    cfg.project_trusted = false;
    cfg.hooks_trusted = false;
    cfg.update_prompt_disabled = false;
    cfg.mem_available_mb = None;
    let mut runner = Fake {
        fail: Some(Probe::Login),
        calls: vec![],
    };
    let errors = check(&cfg, tmp.path(), &mut runner).errors;
    assert_eq!(errors.len(), 5);
    assert!(errors.contains(&"codex login unavailable".into()));
    runner.fail = Some(Probe::Version);
    assert!(check(&config(), tmp.path(), &mut runner)
        .errors
        .contains(&"codex version unavailable".into()));
}

#[test]
fn a_user_hook_is_trusted_only_with_codex_trust_record() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let hooks = home.path().join("hooks.json");
    std::fs::write(
        &hooks,
        r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"a"},{"type":"command","command":"b"}]}]}}"#,
    )
    .unwrap();
    let key = |n: u8| {
        let key = format!("{}:session_start:0:{n}", hooks.display());
        format!(
            "[hooks.state.{}]\ntrusted_hash = 'sha256:x'\n",
            serde_json::to_string(&key).unwrap()
        )
    };
    for (config, trusted) in [
        (String::new(), false),
        (key(0), false),
        (key(0) + &key(1), true),
        (key(0) + &key(1) + "[[hooks.Stop]]\n", false),
    ] {
        std::fs::write(home.path().join("config.toml"), &config).unwrap();
        let read = pg_worker_core::host_readiness::settings(
            home.path(),
            project.path(),
            "workspace-write".into(),
        );
        assert_eq!(read.unwrap().hooks_trusted, trusted, "{config}");
    }
}

#[test]
fn a_project_hook_needs_the_users_trust_record_for_its_own_file() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let local = project.path().join(".codex");
    std::fs::create_dir(&local).unwrap();
    let hooks = local.join("hooks.json");
    let config = home.path().join("config.toml");
    let read = || {
        pg_worker_core::host_readiness::settings(
            home.path(),
            project.path(),
            "workspace-write".into(),
        )
        .unwrap()
        .hooks_trusted
    };
    std::fs::write(
        &hooks,
        r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"fixture"}]}]}}"#,
    )
    .unwrap();
    let record = |path: &std::path::Path| {
        let key = serde_json::to_string(&format!("{}:session_start:0:0", path.display())).unwrap();
        format!("[hooks.state.{key}]\ntrusted_hash = 'sha256:fixture'\n")
    };
    std::fs::write(&config, record(&home.path().join("hooks.json"))).unwrap();
    assert!(!read());
    std::fs::write(&config, record(&hooks)).unwrap();
    assert!(read());
    std::fs::write(&config, record(&hooks.canonicalize().unwrap())).unwrap();
    assert!(read());
    std::fs::remove_file(&hooks).unwrap();
    assert!(read());
}

#[test]
fn a_host_allowlist_matches_only_exact_hook_commands() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let allowlist = home.path().join("allowlist.json");
    std::fs::write(&allowlist, r#"["fixture --check"]"#).unwrap();
    let config = home.path().join("config.toml");
    for (command, trusted) in [("fixture --check", true), ("fixture --other", false)] {
        std::fs::write(
            &config,
            format!("[[hooks.SessionStart]]\n[[hooks.SessionStart.hooks]]\ntype = 'command'\ncommand = '{command}'\n"),
        )
        .unwrap();
        let read = pg_worker_core::host_readiness::settings_with_hook_allowlist(
            home.path(),
            project.path(),
            "workspace-write".into(),
            Some(&allowlist),
        )
        .unwrap();
        assert_eq!(read.hooks_trusted, trusted);
    }
}

#[test]
fn reads_trust_and_update_settings_without_executing_hooks() {
    let tmp = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let quoted =
        serde_json::to_string(&project.path().canonicalize().unwrap().to_string_lossy()).unwrap();
    std::fs::write(
        tmp.path().join("config.toml"),
        format!(
            "check_for_update_on_startup = false\n[projects.{quoted}]\ntrust_level = 'trusted'\n"
        ),
    )
    .unwrap();
    let cfg = pg_worker_core::host_readiness::settings(
        tmp.path(),
        project.path(),
        "workspace-write".into(),
    )
    .unwrap();
    assert!(cfg.project_trusted && cfg.update_prompt_disabled && cfg.hooks_trusted);
    std::fs::write(tmp.path().join("hooks.json"), "{}").unwrap();
    assert!(
        !pg_worker_core::host_readiness::settings(
            tmp.path(),
            project.path(),
            "workspace-write".into()
        )
        .unwrap()
        .hooks_trusted
    );
}

#[test]
fn real_commit_child_writes_only_temporary_git_metadata() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = std::process::Command::new("git");
    cmd.current_dir(tmp.path()).args(["init", "-q"]);
    pg_worker_core::host_command::output(&mut cmd, std::time::Duration::from_secs(10)).unwrap();
    pg_worker_core::host_readiness::commit_child(tmp.path()).unwrap();
    assert!(tmp.path().join("ready.txt").is_file());
}

#[test]
fn writer_placement_requires_workspace_write_readiness() {
    use pg_worker_core::host_readiness::{Record, WRITER_SANDBOX};
    let mut record = Record {
        host: "worker".into(),
        sandbox: "workspace-write".into(),
        checked_at: 100,
        errors: vec![],
        sandbox_status: pg_worker_core::host_readiness::SandboxStatus::from_probe(Ok(())),
    };
    assert_eq!(record.refusal("worker", WRITER_SANDBOX, 100), None);
    record.sandbox = "danger-full-access".into();
    assert_eq!(
        record.refusal("worker", WRITER_SANDBOX, 100).as_deref(),
        Some("readiness sandbox mismatch")
    );
}

#[cfg(unix)]
#[test]
fn workspace_write_probe_names_both_git_directories() {
    use pg_worker_core::host_readiness::Native;
    use std::path::PathBuf;

    let tmp = tempfile::tempdir().unwrap();
    let codex = tmp.path().join("codex");
    pg_worker_core::executable_test_support::write_private_executable(
        &codex,
        r#"#!/bin/sh
set -eu
[ "$1" = sandbox ]
[ "$2" = -c ]
[ "$3" = 'sandbox_mode="workspace-write"' ]
[ "$4" = -c ]
[ "$5" = sandbox_workspace_write.network_access=true ]
[ "$6" = -c ]
case "$7" in
    sandbox_workspace_write.writable_roots=*'/repository/.git"'*'/repository/.git/worktrees/worktree"'*) ;;
    *) exit 2 ;;
esac
shift 7
[ "$1" = -- ]
shift
exec "$@"
"#,
    );
    let mut runner = Native {
        codex,
        executable: PathBuf::from(env!("CARGO_BIN_EXE_pg-host-readiness")),
        tool_path: None,
    };
    runner
        .probe(Probe::Commit, tmp.path(), "workspace-write")
        .unwrap();
    assert!(tmp.path().join("worktree/ready.txt").is_file());
}

#[cfg(unix)]
#[test]
fn failed_bwrap_probe_is_persisted_and_refuses_placement() {
    use pg_worker_core::host_readiness::{Native, Record, WRITER_SANDBOX};
    use pg_worker_core::package_placement::{refusal, Candidate, Policy};

    let tmp = tempfile::tempdir().unwrap();
    let codex = tmp.path().join("codex");
    pg_worker_core::executable_test_support::write_private_executable(&codex, "#!/bin/sh\ncase \"$1\" in sandbox) >&2 echo 'bwrap: setting up uid map: Permission denied'; exit 1;; esac\n");
    let mut runner = Native {
        codex,
        executable: env!("CARGO_BIN_EXE_pg-host-readiness").into(),
        tool_path: None,
    };
    let report = check(&config(), tmp.path(), &mut runner);
    assert!(!report.sandbox_status.sandbox_ok);
    Record {
        host: "worker".into(),
        sandbox: WRITER_SANDBOX.into(),
        checked_at: 100,
        errors: report.errors,
        sandbox_status: report.sandbox_status,
    }
    .save(tmp.path())
    .unwrap();
    let candidate = Candidate {
        id: "worker".into(),
        workstation: false,
        ssh: None,
        readiness: Some(Record::read(tmp.path(), "worker", WRITER_SANDBOX).unwrap()),
        sample: None,
    };
    let reason = refusal(&candidate, &Policy::default(), 100).unwrap();
    assert!(reason.starts_with("sandbox_unavailable: bwrap: setting up uid map: Permission denied"));
    assert!(reason.contains("AppArmor"));
}
