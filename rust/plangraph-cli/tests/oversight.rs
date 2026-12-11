use std::fs;
use std::path::Path;
use std::process::Command;

fn oversight_command(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_plangraph"));
    command
        .current_dir(home)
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

/// A friction finding blocks handoff until the operator records its item.
#[test]
fn friction_handoff_refuses_an_unacknowledged_signature() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join(".local/state/plangraph/oversight");
    let inbox = root.join("inbox/overseer/open");
    fs::create_dir_all(&inbox).unwrap();
    let id = "F-20261211T060400Z-friction.untracked-123456789abc";
    let row = serde_json::json!({
        "schema": 1, "id": id, "check": "friction.untracked", "key": "friction test",
        "host": "fixture", "to": ["overseer"], "severity": "WARN", "state": "open",
        "first_seen": "2026-12-11T06:04:00Z", "last_seen": "2026-12-11T06:04:00Z",
        "count": 2, "reopened": 0, "summary": "whitespace rejected (2 in 24h)",
        "evidence": {}, "suggest": ""
    });
    fs::write(inbox.join(format!("{id}.json")), row.to_string()).unwrap();
    let command = || {
        oversight_command(home.path())
            .args(["handoff-check"])
            .output()
            .unwrap()
    };
    let refused = command();
    assert_eq!(refused.status.code(), Some(2), "{refused:?}");
    assert!(String::from_utf8_lossy(&refused.stdout).contains(id));
    oversight(home.path(), &["ack", id, "--item", "plangraph:FIX-A"]);
    let accepted = command();
    assert!(accepted.status.success(), "{accepted:?}");
}

/// The timed evaluator collapses SHA changes and suppresses an open item's signature.
#[cfg(unix)]
#[test]
fn friction_groups_run_records_and_honors_open_keeper_links() {
    use std::os::unix::fs::PermissionsExt;

    let home = tempfile::tempdir().unwrap();
    let state = home.path().join(".local/state/plangraph");
    let bin = home.path().join("bin");
    fs::create_dir(&bin).unwrap();
    let checkout = home.path().join("checkout");
    fs::create_dir_all(checkout.join("lessons")).unwrap();
    let lesson = serde_json::json!({
        "key": "plangraph:LE-KNOWN", "title": "Known failure", "symptom": "Timeout",
        "cause": "Fixture", "fix": "Acknowledged", "enforced_by": null,
        "keeper_state": "closed", "class": "FIX", "merged_into": null,
        "first_seen": null, "recurrences": 1,
        "notes": ["2026-12-11: Friction-Signature: known timeout"]
    });
    fs::write(
        checkout.join("lessons/catalogue.jsonl"),
        format!("{lesson}\n"),
    )
    .unwrap();
    let now = chrono::Utc::now().timestamp();
    for (id, status, sha) in [
        ("run-1", "failed", "a".repeat(40)),
        ("run-2", "failed", "b".repeat(40)),
        ("run-3", "refused", "c".repeat(40)),
        ("run-4", "refused", "d".repeat(40)),
    ] {
        let dir = state.join("runs").join(id);
        fs::create_dir_all(&dir).unwrap();
        let reason = match id {
            "run-3" => "docs map rejected".into(),
            "run-4" => "known timeout".into(),
            _ => format!("whitespace rejected at {sha}"),
        };
        fs::write(
            dir.join("record.json"),
            serde_json::json!({"status": status, "ended": now, "reason": reason}).to_string(),
        )
        .unwrap();
    }
    let stamp = chrono::DateTime::from_timestamp(now, 0)
        .unwrap()
        .to_rfc3339();
    fs::write(
        state.join("pre-push-refusals.jsonl"),
        format!(
            "{}\n",
            serde_json::json!({"at":stamp,"reason":"protected ref rejected"})
        ),
    )
    .unwrap();
    for (name, script) in [
        (
            "git",
            "#!/bin/sh\ncase $1 in remote) echo https://example.test/team/repo.git;; rev-parse) echo \"$FIXTURE_CHECKOUT\";; *) exit 1;; esac",
        ),
        ("gh", "#!/bin/sh\necho '[]'"),
        (
            "systemctl",
            "#!/bin/sh\necho 'fixture.service loaded failed failed Fixture'",
        ),
        (
            "curl",
            "#!/bin/sh\nprintf '%s\\n200\\n' '{\"items\":[{\"key\":\"plangraph:FIX-A\",\"description\":\"Friction-Signature: docs map rejected\"}]}'",
        ),
    ] {
        let cmd = bin.join(name);
        fs::write(&cmd, script).unwrap();
        fs::set_permissions(cmd, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let token_file = home.path().join("fixture-token");
    fs::write(&token_file, "fixture").unwrap();
    let run = || {
        oversight_command(home.path())
            .env("PATH", &bin)
            .env("FIXTURE_CHECKOUT", &checkout)
            .env("PG_URL", "http://example.test")
            .env("PG_TOKEN_FILE", &token_file)
            .args(["run", "--check", "friction.untracked"])
            .output()
            .unwrap()
    };
    let output = run();
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("blind=0"));
    let output = oversight(home.path(), &["inbox", "--json"]);
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(output.lines().last().unwrap()).unwrap();
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert!(rows.iter().all(|row| row["check"] == "friction.untracked"));
    assert!(rows
        .iter()
        .any(|row| row["evidence"]["signature"] == "protected ref rejected"));
    let grouped = rows
        .iter()
        .find(|row| row["evidence"]["signature"] == "whitespace rejected at")
        .unwrap();
    assert_eq!(grouped["count"], 2);
    assert!(rows
        .iter()
        .any(|row| row["evidence"]["signature"] == "failed systemd unit fixture.service"));
    fs::write(bin.join("curl"), "#!/bin/sh\nexit 1").unwrap();
    fs::write(
        bin.join("systemctl"),
        "#!/bin/sh\necho 'new-fixture.service loaded failed failed Fixture'",
    )
    .unwrap();
    let output = run();
    assert!(String::from_utf8_lossy(&output.stdout).contains("blind=1"));
    let inbox = oversight(home.path(), &["inbox", "--json"]);
    assert!(inbox.contains("new-fixture.service"), "{inbox}");
    assert!(inbox.contains("link status unknown"), "{inbox}");
    assert!(inbox.contains("keeper"), "{inbox}");
    assert!(
        !inbox.contains("\"signature\":\"known timeout\""),
        "{inbox}"
    );
}
