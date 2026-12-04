#![cfg(target_os = "linux")]

mod batch_steps_cli_fixture;

use batch_steps_cli_fixture::{Fixture, BASE, ITEMS};
use serde_json::json;
use std::{fs, os::unix::fs::symlink, path::Path, process::Command};

#[test]
#[ignore = "invoked by the launcher fixture"]
fn offline_batch_steps_stub() {
    batch_steps_cli_fixture::stub();
}

#[test]
fn native_batch_steps_registers_and_honors_the_feeder_hold() {
    let fixture = Fixture::new();
    let home = fixture.root().join("home");
    let marker = home.join(".config/plangraph/feeder.off");
    fs::create_dir_all(marker.parent().unwrap()).unwrap();
    let command = |args: &[String]| {
        Command::new(env!("CARGO_BIN_EXE_pg-spawnd"))
            .env_clear()
            .env("HOME", &home)
            .args(args)
            .output()
            .unwrap()
    };
    let help = command(&["--help".into()]);
    assert_eq!(help.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&help.stdout).contains("|batch-steps|"));
    let help = command(&["batch-steps".into(), "--help".into()]);
    assert_eq!(help.status.code(), Some(0), "{help:?}");
    assert!(String::from_utf8_lossy(&help.stdout).contains("batch-steps --repo DIR"));

    let mut args = vec!["batch-steps".into()];
    args.extend(fixture.args());
    let refused = |reason: &str| {
        let output = command(&args);
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(reason),
            "{output:?}"
        );
    };
    fs::write(&marker, "").unwrap();
    refused("feeder.off holds batch launch");
    fs::remove_file(&marker).unwrap();
    symlink(home.join("missing"), &marker).unwrap();
    let request = fs::read(fixture.request()).unwrap();
    fs::remove_file(fixture.request()).unwrap();
    refused("feeder.off holds batch launch");
    fs::write(fixture.request(), request).unwrap();
    fs::remove_file(marker).unwrap();
    refused("request is outside the configured native run directory");
    assert!(fixture.calls().is_empty());
    assert!(!fixture.steps().exists());
    assert!(!fixture
        .steps()
        .with_file_name("batch-steps-inputs.json")
        .exists());
}

#[test]
fn native_batch_steps_resumes_interrupted_claim_through_real_entry() {
    use pg_worker_core::{
        cargo_build_target::Placement, executable_test_support::write_private_executable,
        git_test_support,
    };
    use std::os::unix::process::ExitStatusExt;
    let fixture = Fixture::new();
    let root = fixture.root();
    let repo = root.join("repo");
    let git = |argv: &[&str]| {
        let output = git_test_support::command(&repo)
            .args(argv)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "-qb", "main"]);
    git(&["commit", "--allow-empty", "-qm", "fixture"]);
    let base = git(&["rev-parse", "HEAD"]);
    let origin = "https://example.invalid/demo/repo.git";
    git(&["remote", "add", "origin", origin]);

    let tools = root.join("bin");
    fs::create_dir(&tools).unwrap();
    let path = format!("{}:/usr/bin:/bin", tools.display());
    write_private_executable(
        tools.join("pg"),
        r#"#!/bin/sh
test "$1" = claim-batch || exit 99
first=
test -e "$(pwd)/fixture-keeper-calls" || first=1
printf '%s\n' "$PG_IDEMPOTENCY_KEY" >> "$(pwd)/fixture-keeper-calls"
if [ "$first" = 1 ]; then
    test "$(readlink -f "/proc/$PPID/exe")" = "$B27_FIXTURE_DAEMON" || exit 98
    kill -KILL "$PPID"
    exit 99
fi
printf '%s\n' '{"results":[{"key":"demo:ONE","error":"fixture_refused"},{"key":"demo:TWO","error":"fixture_refused"}]}'
exit 2
"#,
    );
    write_private_executable(
        tools.join("plangraph"),
        "#!/bin/sh\ncat >/dev/null\nexit 0\n",
    );
    let provider = tools.join("provider");
    write_private_executable(&provider, "#!/bin/sh\ntouch provider-called\nexit 99\n");
    let record_path = fixture.request().with_file_name("record.json");
    let record = json!({"run_id":"run-fixture", "run_kind":"native-codex", "host":"fixture",
        "status":"running", "repo":repo, "role":"implement", "started":1, "tool_path":path, "base_ref":"refs/heads/main"});
    let placement = root.join("cargo");
    fs::create_dir(&placement).unwrap();
    fs::write(&record_path, record.to_string()).unwrap();
    fs::write(
        fixture.request(),
        json!({"record_path":record_path, "record":record,
        "prompt":"fixture prompt\n", "cargo_build":Placement::legacy(placement),
        "card":{"base_ref":"refs/heads/main", "lane_admitted":true,"item_keys":ITEMS,
            "push_ref":"refs/heads/lane/fixture", "batch_steps":{"batch_key":"batch-1",
                "repo":"demo/repo", "origin":origin, "base":base,
                "ci_class_command":provider,"train_join_command":provider}}})
        .to_string(),
    )
    .unwrap();

    let mut args = fixture.args();
    for (flag, value) in [
        ("--base", base),
        ("--ci-class-command", provider.display().to_string()),
        ("--train-join-command", provider.display().to_string()),
    ] {
        let pos = args.iter().position(|arg| arg == flag).unwrap();
        args[pos + 1] = value;
    }
    let daemon = Path::new(env!("CARGO_BIN_EXE_pg-spawnd"))
        .canonicalize()
        .unwrap();
    let command = || {
        Command::new(&daemon)
            .env_clear()
            .env("HOME", root)
            .env("PLANGRAPH_SPAWN_STATE", root)
            .env("PLANGRAPH_HOST_NAME", "fixture")
            .env("B27_FIXTURE_DAEMON", &daemon)
            .env("PATH", &path)
            .arg("batch-steps")
            .args(&args)
            .output()
            .unwrap()
    };
    let interrupted = command();
    assert_eq!(
        interrupted.status.signal(),
        Some(libc::SIGKILL),
        "{interrupted:?}"
    );
    assert!(fixture.steps().is_file());
    assert!(fixture.rows().is_empty());
    let result = command();
    assert_eq!(result.status.code(), Some(4), "{result:?}");
    let receipt: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(receipt["outcome"], "failed");
    assert_eq!(receipt["step"], "claim");
    let calls = fs::read_to_string(repo.join("fixture-keeper-calls")).unwrap();
    let keys: Vec<_> = calls.lines().collect();
    assert_eq!(keys.len(), 2);
    assert_eq!(keys[0].len(), 64);
    assert_eq!(keys[0], keys[1]);
    assert_eq!(fixture.rows().len(), 2);
    assert!(!repo.join("provider-called").exists());
    assert!(!fixture.request().with_file_name("worktree").exists());
}

#[test]
fn killed_batch_steps_resumes_with_original_session() {
    let fixture = Fixture::new();
    fixture.interrupt("after-review");
    let saved = fs::read(fixture.steps()).unwrap();
    let prefix = fixture.rows();
    let calls = fixture.calls();
    assert_eq!(
        calls,
        ["claim", "worktree", "write", "fast_checks", "review"]
    );
    // Simulate a death after the review row was published but before its intent was cleared.
    fixture.intent(json!({"step":"review","step_index":4,"attempt":1}));
    let finished = fixture.run("accept");
    assert_eq!(finished.stdout.lines().next(), Some("fixture launch began"));
    assert_eq!(finished.stdout.lines().last(), Some("fixture launch ended"));
    let expected = json!({"batch_key":"batch-1", "steps":fixture.steps(),
        "outcome":"joined", "train":"fixture-train", "manifest":"fixture-manifest"});
    finished.receipt(0, expected.clone());
    assert_eq!(&fixture.rows()[..prefix.len()], prefix);
    let resumed = fs::read(fixture.steps()).unwrap();
    let saved_rows = saved.strip_suffix(b"\n  ]\n}").unwrap();
    assert_eq!(
        resumed.strip_prefix(saved_rows).unwrap().first(),
        Some(&b',')
    );
    assert_eq!(
        &fixture.calls()[calls.len()..],
        [
            "fix",
            "fast_checks",
            "review",
            "push",
            "ci_class",
            "train_join"
        ]
    );
    let joined = fixture.rows();
    fixture.run("accept").receipt(0, expected);
    assert_eq!(fixture.rows(), joined);
    assert_eq!(fixture.calls().len(), 11);
}

#[test]
fn batch_steps_refuses_mismatched_or_uncertain_resume() {
    let fixture = Fixture::new();
    fixture.interrupt("after-review");
    let rows = fixture.rows();
    let calls = fixture.calls();
    let mut wrong_base = fixture.args();
    let base = wrong_base.iter_mut().find(|arg| *arg == BASE).unwrap();
    *base = "f".repeat(40);
    fixture.run_args("accept", &wrong_base).refusal("base");
    let mut wrong_request = fixture.args();
    let request = wrong_request
        .iter_mut()
        .find(|arg| Path::new(arg.as_str()) == fixture.request())
        .unwrap();
    *request = fixture
        .root()
        .join("other/native-request.json")
        .to_str()
        .unwrap()
        .into();
    fixture
        .run_args("accept", &wrong_request)
        .refusal("request");
    fs::write(fixture.brief(), "edited\n").unwrap();
    fixture.run("accept").refusal("brief");
    fs::write(fixture.brief(), "fixture prompt\n").unwrap();
    fixture.intent(json!({"step":"fix","step_index":5,"attempt":1}));
    fixture.run("accept").refusal("uncertain");
    assert_eq!(fixture.rows(), rows);
    assert_eq!(fixture.calls(), calls);
    assert!(fixture.root().join("calls").is_file());
}

#[test]
fn batch_steps_checks_the_cli_before_starting_actions() {
    let fixture = Fixture::new();
    let help = fixture.run_args("accept", &["--help".into()]);
    assert_eq!(help.code, Some(0));
    assert!(
        help.stdout.contains("pg-spawnd batch-steps --repo DIR"),
        "{}",
        help.stdout
    );
    let mut args = fixture.args();
    args.extend(["--base".into(), BASE.into()]);
    fixture
        .run_args("accept", &args)
        .refusal("--base given twice");
    let mut args = fixture.args();
    args.extend(["--item".into(), ITEMS[0].into()]);
    fixture.run_args("accept", &args).refusal("duplicate item");
    let mut args = fixture.args();
    args.truncate(args.len() - 2);
    fixture
        .run_args("accept", &args)
        .refusal("--train-join-command is required");
    let mut args = fixture.args();
    *args.last_mut().unwrap() = "relative".into();
    fixture.run_args("accept", &args).refusal("absolute");
    let mut args = fixture.args();
    *args.last_mut().unwrap() = fixture
        .root()
        .join("missing-provider")
        .to_str()
        .unwrap()
        .into();
    fixture.run_args("accept", &args).refusal("provider");
    assert!(fixture.calls().is_empty());
    assert!(!fixture.steps().exists());
}

#[test]
fn batch_steps_restores_round_cap_and_terminal_outcome() {
    let fixture = Fixture::new();
    fixture.interrupt("after-review");
    let expected = json!({"batch_key":"batch-1", "steps":fixture.steps(),
        "outcome":"fix_rounds_exhausted", "rounds":7});
    fixture.run("reject").receipt(5, expected.clone());
    let calls = fixture.calls();
    assert_eq!(calls.iter().filter(|step| *step == "review").count(), 8);
    assert_eq!(calls.iter().filter(|step| *step == "fix").count(), 7);
    fixture.run("accept").receipt(5, expected);
    assert_eq!(fixture.calls(), calls);
}

#[test]
fn batch_steps_reports_typed_failure_and_refuses_an_unsaved_attempt() {
    let fixture = Fixture::new();
    fixture.run("failed").receipt(
        4,
        json!({"batch_key":"batch-1", "steps":fixture.steps(),
        "outcome":"failed", "step":"write", "step_index":2, "reason":"fixture write failed"}),
    );
    let fixture = Fixture::new();
    let failure = fixture.run("fail-intent");
    assert_eq!(failure.code, Some(6), "{failure:?}");
    let receipt = failure.json();
    assert_eq!(receipt["outcome"], "not_saved");
    assert_eq!(receipt["step_index"], 1);
    assert!(receipt["reason"].as_str().unwrap().contains("intent"));
    assert_eq!(fixture.calls(), ["claim"]);
    assert_eq!(fixture.rows().len(), 1);
}

#[test]
fn batch_steps_refuses_a_corrupt_or_missing_bound_prefix_and_active_owner() {
    let fixture = Fixture::new();
    let guard = fixture.lock();
    fixture.run("accept").refusal("supervisor");
    assert!(fixture.calls().is_empty());
    drop(guard);
    fixture.interrupt("after-review");
    let calls = fixture.calls();
    fs::write(fixture.steps(), b"{").unwrap();
    fixture.run("accept").refusal("steps file");
    fs::remove_file(fixture.steps()).unwrap();
    fixture.run("accept").refusal("bound steps file is missing");
    assert_eq!(fixture.calls(), calls);
}

#[test]
fn batch_steps_refuses_an_edited_valid_checkpoint() {
    let fixture = Fixture::new();
    fixture.interrupt("after-review");
    let calls = fixture.calls();
    let saved = fs::read(fixture.steps()).unwrap();
    let mut edited: serde_json::Value = serde_json::from_slice(&saved).unwrap();
    edited["rows"][0]["stage"]["started_at_ms"] = json!(0);
    let edited = serde_json::to_vec_pretty(&edited).unwrap();
    assert_ne!(saved, edited);
    let steps: pg_worker_core::batch_steps::BatchSteps = serde_json::from_slice(&edited).unwrap();
    steps.validate().unwrap();
    fs::write(fixture.steps(), &edited).unwrap();

    fixture.run("accept").refusal("steps file digest");
    assert_eq!(fixture.calls(), calls);
    assert_eq!(fs::read(fixture.steps()).unwrap(), edited);
    fs::write(fixture.steps(), saved).unwrap();
    assert_eq!(fixture.run("accept").json()["outcome"], "joined");
}

#[test]
fn batch_steps_refuses_oversized_saved_records() {
    let padding = vec![b' '; pg_spawnd::record_file::MAX_RECORD_BYTES as usize];
    for name in [
        "steps.json",
        "batch-steps-inputs.json",
        "batch-steps-intent.json",
    ] {
        let fixture = Fixture::new();
        fixture.interrupt("after-review");
        fixture.intent(json!({"step":"review","step_index":4,"attempt":1}));
        let calls = fixture.calls();
        let path = fixture.steps().with_file_name(name);
        let mut bytes = fs::read(&path).unwrap();
        bytes.extend_from_slice(&padding);
        fs::write(path, bytes).unwrap();

        fixture.run("accept").refusal("record size limit");
        assert_eq!(fixture.calls(), calls, "{name}");
    }
}
