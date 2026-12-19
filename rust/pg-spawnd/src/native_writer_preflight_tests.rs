use super::*;
use crate::native_writer_host::sandbox_tests::fixture_host;
use std::fs;
use std::os::unix::process::ExitStatusExt;
use std::process::{ExitStatus, Output};

/// A denied Git or Cargo path stops the turn before launching the model.
#[test]
fn native_preflight_refuses_unwritable_git_or_cargo_before_the_model() {
    let tmp = tempfile::tempdir().unwrap();
    let (host, _, _) = fixture_host(&tmp);
    let run = host.record_path.parent().unwrap();
    fs::create_dir_all(run).unwrap();
    let fake = tmp.path().join("codex");
    fs::write(
        tmp.path().join("config.toml"),
        "approval_policy = \"never\"\n",
    )
    .unwrap();
    let mut writer = host.writer_command(&fake, None, run).unwrap();
    writer.env("CODEX_HOME", tmp.path());
    for denied in ["git", "cargo"] {
        let mut inspected = false;
        let result = preflight_with(&host, &fake, &writer, |cmd, _| {
            let args: Vec<_> = cmd.get_args().collect();
            let denied_write = cmd.get_program() == fake.as_os_str()
                && args.iter().any(|arg| *arg == "--child-check-writes");
            if denied_write {
                inspected = true;
                assert!(args.iter().any(|arg| *arg == "git"));
                assert!(args.iter().any(|arg| *arg == "cargo"));
            }
            Ok(Output {
                status: ExitStatus::from_raw(if denied_write { 256 } else { 0 }),
                stdout: Vec::new(),
                stderr: if denied_write {
                    format!("preflight_write: {denied}\n").into_bytes()
                } else {
                    Vec::new()
                },
            })
        });
        assert_eq!(result.unwrap_err(), format!("preflight_write: {denied}"));
        assert!(inspected);
    }
}

#[test]
fn native_write_probe_checks_the_writers_temporary_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let (host, _, _) = fixture_host(&tmp);
    let run = host.record_path.parent().unwrap();
    fs::create_dir_all(run).unwrap();
    let codex = tmp.path().join("codex");
    for windows in [false, true] {
        let writer = host
            .writer_command_for_platform(&codex, None, run, windows)
            .unwrap();
        let probe = host
            .sandboxed_writer_command(
                &codex,
                run,
                windows,
                super::super::WriterInvocation::WriteProbe(&codex),
            )
            .unwrap();
        let env = |command: &Command, name: &str| {
            command
                .get_envs()
                .find_map(|(key, value)| (key == name).then_some(value).flatten())
                .unwrap()
                .to_owned()
        };
        let expected = env(&writer, "TMPDIR");
        assert!(Path::new(&expected).starts_with(run));
        assert_eq!(env(&probe, "TMPDIR"), expected);
        if windows {
            assert_eq!(env(&probe, "TEMP"), expected);
            assert_eq!(env(&probe, "TMP"), expected);
        }
        let args: Vec<_> = probe.get_args().collect();
        for setting in [
            "sandbox_workspace_write.exclude_slash_tmp=true",
            "sandbox_workspace_write.exclude_tmpdir_env_var=true",
        ] {
            assert!(args.contains(&std::ffi::OsStr::new(setting)), "{setting}");
        }
        let start = args
            .iter()
            .position(|arg| *arg == "--child-check-writes")
            .unwrap();
        let (targets, remainder) = args[start + 1..].as_chunks::<2>();
        assert!(remainder.is_empty());
        let target = targets.iter().find(|pair| pair[0] == "temp").unwrap()[1];
        assert_eq!(target, expected.as_os_str());
        child_check_writes(&["temp".into(), target.to_str().unwrap().into()]).unwrap();
    }
}

/// The write probe and resumed turn enter the same lab scope with the same Cargo target.
#[cfg(target_os = "linux")]
#[test]
fn resumed_lab_preflight_enters_the_writer_jail() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut host, _, _) = fixture_host(&tmp);
    let run = host.record_path.parent().unwrap();
    fs::create_dir_all(run).unwrap();
    let fake = tmp.path().join("codex");
    fs::write(&fake, []).unwrap();
    let jail = tmp.path().join("jail");
    fs::write(&jail, []).unwrap();
    host.lab.enabled = true;
    host.lab.jail_bin = Some(jail.clone());
    let writer = host
        .writer_command(&fake, Some("saved-session"), run)
        .unwrap();
    assert_eq!(writer.get_program(), "systemd-run");
    let env_target = writer
        .get_args()
        .find_map(|arg| arg.to_str()?.strip_prefix("CARGO_TARGET_DIR="))
        .unwrap();
    let roots = writer
        .get_args()
        .find(|arg| {
            arg.to_string_lossy()
                .starts_with("sandbox_workspace_write.writable_roots=")
        })
        .unwrap();
    let mut captured = false;
    probe_writes(&host, &fake, &writer, &mut |probe, _| {
        captured = true;
        assert_eq!(probe.get_program(), writer.get_program());
        let args: Vec<_> = probe.get_args().collect();
        assert!(args.contains(&jail.as_os_str()));
        assert!(args.windows(2).any(|pair| pair == ["cargo", env_target]));
        let temp = run.join("lab-tmp");
        assert!(args
            .windows(2)
            .any(|pair| pair == ["temp", temp.to_str().unwrap()]));
        assert!(args.iter().any(|arg| *arg == "--child-check-writes"));
        assert!(args.contains(&roots));
        Ok(Output {
            status: ExitStatus::from_raw(0),
            stdout: vec![],
            stderr: vec![],
        })
    })
    .unwrap();
    assert!(captured);
}

/// Only the parent Git process's failed pre-push hook proves no ref update was sent.
#[test]
fn publication_trace_classifies_only_the_parent_pre_push_decline() {
    let tmp = tempfile::tempdir().unwrap();
    let (host, repo, _) = fixture_host(&tmp);
    let git = |args: &[&str]| {
        let output = pg_worker_core::git_test_support::command(&repo)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    git(&["init", "--bare", "origin.git"]);
    git(&[
        "remote",
        "add",
        "origin",
        repo.join("origin.git").to_str().unwrap(),
    ]);
    fs::create_dir_all(host.record_path.parent().unwrap()).unwrap();
    pg_worker_core::executable_test_support::write_private_executable(
        repo.join(".git/hooks/pre-push"),
        "#!/bin/sh\nexit 23\n",
    );
    let error = host
        .publication_git(&["push", "origin", "HEAD:refs/heads/fixture"])
        .unwrap_err();
    assert!(error.starts_with(LOCAL_HOOK_DECLINED), "{error}");
    assert_eq!(trace_push_failure(concat!(
        "{\"event\":\"start\",\"sid\":\"parent\"}\n",
        "{\"event\":\"child_start\",\"sid\":\"parent\",\"child_class\":\"hook\",\"hook_name\":\"pre-push\",\"child_id\":0}\n",
        "{\"event\":\"child_exit\",\"sid\":\"nested\",\"child_id\":0,\"code\":1}\n",
        "{\"event\":\"child_exit\",\"sid\":\"parent\",\"child_id\":0,\"code\":0}\n",
        "{\"event\":\"exit\",\"sid\":\"parent\",\"code\":1}\n",
    ), "transport failed".into()), "transport failed");
}
