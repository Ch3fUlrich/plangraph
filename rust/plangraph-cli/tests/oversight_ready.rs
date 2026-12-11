#![cfg(unix)]

use pg_worker_core::executable_test_support::write_private_executable;
use serde_json::json;
use std::{fs, process::Command};

/// Report each overdue accepted head once, with its current landing status.
#[test]
fn ready_head_waits_an_hour_and_is_reported_once() {
    let home = tempfile::tempdir().unwrap();
    let ready = "a".repeat(40);
    let red = "b".repeat(40);
    let draft = "c".repeat(40);
    let unreviewed = "d".repeat(40);
    let folded = "e".repeat(40);
    let now = chrono::Utc::now();
    let since = now - chrono::Duration::minutes(61);
    let stamp = since.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let root = home.path().join(".local/state/plangraph");
    for (i, head) in [&ready, &red, &draft, &folded].into_iter().enumerate() {
        let run = root.join(format!("runs/run-fixture{i}"));
        fs::create_dir_all(&run).unwrap();
        fs::write(
            run.join("record.json"),
            json!({"status":"completed","reviews":[{"head":head,"verdict":"ACCEPT",
                "head_acceptance":{"head":head,"accepted_at":since.timestamp(),"seat_runs":["run-seat"]}}]}).to_string(),
        )
        .unwrap();
    }
    let mut pulls = Vec::new();
    for (i, head) in [&ready, &red, &draft, &unreviewed, &folded]
        .into_iter()
        .enumerate()
    {
        pulls.push(
            json!({"number":i+1,"draft":head==&draft,"base":{"ref":"main"},
            "state":"open","mergeable":true,"head":{"sha":head,"ref":"lane/fixture"}}),
        );
    }
    let script = format!(
        "#!/bin/sh\ncase \"$*\" in
           *required_status_checks*) echo '{{\"checks\":[{{\"context\":\"tests\",\"app_id\":42}}]}}';;
           *branches/main*) echo '{{\"commit\":{{\"sha\":\"{}\"}}}}';;
           *pulls/1*) echo '{}';;
           *pulls/2*) echo '{}';;
           *pulls*) echo '{}';;
           *compare*{folded}*) echo '{{\"status\":\"ahead\"}}';;
           *compare*) echo '{{\"status\":\"behind\"}}';;
           *check-runs*)
             case \"$*\" in
               *{ready}*) head={ready}; conclusion=success;;
               *{red}*) head={red}; conclusion=failure;;
               *) exit 1;;
             esac
             printf '{{\"check_runs\":[{{\"head_sha\":\"%s\",\"name\":\"tests\",\"status\":\"completed\",\"conclusion\":\"%s\",\"app\":{{\"id\":42}},\"completed_at\":\"{stamp}\"}}]}}' \"$head\" \"$conclusion\";;
           *) exit 1;;
         esac",
        "f".repeat(40),
        pulls[0],
        pulls[1],
        json!(pulls)
    );
    let git = home.path().join("git");
    let gh = home.path().join("gh");
    write_private_executable(
        git,
        "#!/bin/sh\ncase \"$*\" in\n*'remote get-url origin'*) echo https://example.test/team/repo.git;;\n*'rev-parse '*) echo .git;;\n*) exit 128;;\nesac",
    );
    write_private_executable(gh, script);
    let command = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_plangraph"))
            .env_clear()
            .env("PATH", home.path())
            .env("HOME", home.path())
            .env("PLANGRAPH_ENV_FILE", home.path().join("empty.env"))
            .arg("oversight")
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    // The waiting-head report names the head, its age in minutes and why it has not landed.
    let statuses = [
        (&ready, "ready #1"),
        (&red, "gate red #2 \"tests\""),
        (&draft, "draft #3"),
    ];
    let mut last_alarms = Vec::new();
    for _ in 0..2 {
        let pass = command(&["run", "--check", "pr.ready"]);
        let alarms: Vec<_> = pass.lines().filter(|s| s.starts_with("ALARM ")).collect();
        assert_eq!(alarms.len(), statuses.len(), "{pass}");
        for (head, status) in statuses {
            let prefix = format!("ALARM {head} ");
            let suffix = format!(" min {status}");
            let alarm = alarms
                .iter()
                .find(|line| line.starts_with(&prefix))
                .unwrap_or_else(|| panic!("missing alarm for {head}: {pass}"));
            let minutes: u64 = alarm
                .strip_prefix(&prefix)
                .and_then(|value| value.strip_suffix(&suffix))
                .unwrap_or_else(|| panic!("unexpected readiness alarm: {alarm}"))
                .parse()
                .unwrap();
            assert!(minutes >= 61, "{alarm}");
        }
        last_alarms = alarms.into_iter().map(str::to_owned).collect();
    }
    let inbox = command(&["inbox", "--open", "--json"]);
    let rows: Vec<serde_json::Value> = serde_json::from_str(inbox.lines().last().unwrap()).unwrap();
    assert_eq!(rows.len(), last_alarms.len(), "{rows:?}");
    for alarm in last_alarms {
        assert!(rows.iter().any(|row| row["summary"] == alarm), "{rows:?}");
    }
}
