use std::fs;
use std::path::Path;
use std::process::Command;

fn oversight_command(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_plangraph"));
    command
        .env_clear()
        .env("HOME", home)
        .env("PLANGRAPH_ENV_FILE", home.join("empty.env"))
        .arg("oversight");
    command
}

fn oversight(home: &Path, args: &[&str]) -> String {
    let output = oversight_command(home).args(args).output().unwrap();
    assert!(
        output.status.success(),
        "oversight {args:?} exited {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn due_check_uses_deploy_roles_with_environment_precedence() {
    for (env_role, file_role, matches) in [
        (Some("worker"), "wsl", true),
        (Some("wsl"), "worker", false),
        (Some(" \t "), "worker", true),
        (None, "keeper", true),
    ] {
        let home = tempfile::tempdir().unwrap();
        let config = home.path().join(".config/plangraph");
        let feeder = home.path().join(".local/state/plangraph/feeder");
        fs::create_dir_all(&config).unwrap();
        fs::create_dir_all(&feeder).unwrap();
        fs::write(config.join("host-roles"), file_role).unwrap();
        fs::write(
            feeder.join("events.jsonl"),
            include_str!("fixtures/oversight/feeder-error.jsonl"),
        )
        .unwrap();
        let mut command = oversight_command(home.path());
        if let Some(role) = env_role {
            command.env("PG_HOST_ROLES", role);
        }
        let output = command.args(["run", "--due"]).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        let inbox = oversight(home.path(), &["inbox", "--role", "overseer"]);
        assert_eq!(inbox.contains("feeder.error"), matches, "{inbox}");
    }
}

#[test]
fn due_check_refuses_unknown_env_or_file_role_before_heartbeat() {
    for (env_role, file_role) in [(Some("wroker"), "worker"), (None, "wroker")] {
        let home = tempfile::tempdir().unwrap();
        let config = home.path().join(".config/plangraph");
        fs::create_dir_all(&config).unwrap();
        fs::write(config.join("host-roles"), file_role).unwrap();
        let mut command = oversight_command(home.path());
        if let Some(role) = env_role {
            command.env("PG_HOST_ROLES", role);
        }
        let output = command.args(["run", "--due"]).output().unwrap();
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.contains("unknown host role \"wroker\""), "{stderr}");
        let inbox = oversight(home.path(), &["inbox", "--role", "overseer"]);
        assert!(inbox.starts_with("RUNNER STALE"), "{inbox}");
    }
}

#[test]
fn custom_dedup_template_controls_the_finding_key() {
    let home = tempfile::tempdir().unwrap();
    let feeder = home.path().join(".local/state/plangraph/feeder");
    fs::create_dir_all(&feeder).unwrap();
    fs::write(
        feeder.join("events.jsonl"),
        include_str!("fixtures/oversight/feeder-error.jsonl"),
    )
    .unwrap();
    let config = home.path().join("checks.toml");
    fs::write(
        &config,
        include_str!("../src/oversight/checks.toml").replace(
            "feeder.error:<host>:<normalized reason>",
            "<check>:custom:<host>:<normalized reason>",
        ),
    )
    .unwrap();
    let run = oversight_command(home.path())
        .env("PLANGRAPH_OVERSIGHT_CHECKS", config)
        .env("PLANGRAPH_HOST_NAME", "fixture")
        .args(["run", "--check", "feeder.error"])
        .output()
        .unwrap();
    assert!(run.status.success(), "{run:?}");
    let output = oversight(home.path(), &["inbox", "--role", "overseer", "--json"]);
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(output.lines().last().unwrap()).unwrap();
    assert_eq!(
        rows[0]["key"],
        "feeder.error:custom:fixture:keeper unavailable"
    );
}

#[test]
fn forced_stale_check_records_the_missing_previous_heartbeat() {
    let home = tempfile::tempdir().unwrap();
    let run = oversight_command(home.path())
        .env("PLANGRAPH_HOST_NAME", " \t ")
        .env("HOSTNAME", "fixture")
        .args(["run", "--check", "oversight.stale"])
        .output()
        .unwrap();
    assert!(run.status.success(), "{run:?}");
    assert_eq!(run.stdout, b"OVERSIGHT checked=1 blind=0 dropped=0\n");
    let output = oversight(home.path(), &["inbox", "--role", "overseer", "--json"]);
    let (runner, rows) = output.split_once('\n').unwrap();
    assert!(runner.starts_with("RUNNER OK"), "{runner}");
    let rows: Vec<serde_json::Value> = serde_json::from_str(rows).unwrap();
    assert_eq!(rows[0]["check"], "oversight.stale");
    assert_eq!(rows[0]["host"], "fixture");
    assert_eq!(rows[0]["summary"], "runner heartbeat is missing");
}

#[test]
fn error_true_fires_and_escalates_at_two() {
    let home = tempfile::tempdir().unwrap();
    let feeder = home.path().join(".local/state/plangraph/feeder");
    fs::create_dir_all(&feeder).unwrap();
    let events = feeder.join("events.jsonl");
    let error = include_str!("fixtures/oversight/feeder-error.jsonl");
    fs::write(&events, error).unwrap();

    oversight(home.path(), &["run", "--check", "feeder.error"]);
    let inbox = oversight(home.path(), &["inbox", "--role", "overseer"]);
    assert!(
        inbox.contains("WARN") && inbox.contains("feeder.error"),
        "{inbox}"
    );

    fs::write(&events, format!("{error}{error}")).unwrap();
    oversight(home.path(), &["run", "--check", "feeder.error"]);
    let inbox = oversight(home.path(), &["inbox", "--role", "overseer"]);
    assert!(
        inbox.contains("URGENT") && inbox.contains("feeder.error"),
        "{inbox}"
    );
}

#[test]
fn first_run_advances_heartbeat_and_a_seeded_finding_clears() {
    use serde_json::Value;
    use std::io::Write;

    let home = tempfile::tempdir().unwrap();
    let feeder = home.path().join(".local/state/plangraph/feeder");
    fs::create_dir_all(&feeder).unwrap();
    let events = feeder.join("events.jsonl");
    fs::write(
        &events,
        include_str!("fixtures/oversight/feeder-error.jsonl"),
    )
    .unwrap();

    let read = || {
        let output = oversight(home.path(), &["inbox", "--role", "overseer", "--json"]);
        let (runner, body) = output.split_once('\n').unwrap();
        (
            runner.to_owned(),
            serde_json::from_str::<Vec<Value>>(body).unwrap(),
        )
    };
    assert!(read().0.starts_with("RUNNER STALE"));

    let run = || oversight(home.path(), &["run", "--check", "feeder.error"]);
    run();
    let (runner, findings) = read();
    assert!(runner.starts_with("RUNNER OK"));
    let finding = findings
        .iter()
        .find(|row| row["check"] == "feeder.error")
        .unwrap();
    assert_eq!(finding["state"], "open");
    let id = finding["id"].as_str().unwrap();
    oversight(
        home.path(),
        &["ack", id, "--item", "PLAN-FIX", "--lesson", "LE-FEEDER"],
    );

    let mut log = fs::OpenOptions::new().append(true).open(events).unwrap();
    for _ in 0..3 {
        writeln!(log, r#"{{"decision":"idle","dry_run":false}}"#).unwrap();
        run();
    }

    let (runner, findings) = read();
    assert!(runner.starts_with("RUNNER OK"));
    let cleared = findings.iter().find(|row| row["id"] == id).unwrap();
    assert_eq!(cleared["state"], "cleared");
    assert_eq!(cleared["ack"]["lesson"], "LE-FEEDER");
    let fix = "a".repeat(40);
    oversight(home.path(), &["ack", id, "--fix", &fix]);
    assert!(read().1.iter().all(|finding| finding["id"] != id));
}
