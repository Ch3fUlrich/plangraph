#![cfg(unix)]

use pg_worker_core::executable_test_support::write_private_executable;
use serde_json::json;
use std::{fs, process::Command};

/// Only a green, reviewed, unfolded exact head generates one READY finding.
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
    for (i, head) in [&red, &draft, &folded].into_iter().enumerate() {
        let run = root.join(format!("runs/run-fixture{i}"));
        fs::create_dir_all(&run).unwrap();
        fs::write(
            run.join("record.json"),
            json!({"status":"completed","reviews":[{"head":head,"verdict":"ACCEPT",
                "head_acceptance":{"head":head,"accepted_at":since.timestamp(),"seat_runs":["run-seat"]}}]}).to_string(),
        )
        .unwrap();
    }
    let receipts = root.join("landing/delta-acceptance");
    fs::create_dir_all(&receipts).unwrap();
    fs::write(
        receipts.join(format!("{ready}.json")),
        json!({"head":ready,"run_id":"run-train","accepted_at":since.timestamp()}).to_string(),
    )
    .unwrap();
    let mut pulls = Vec::new();
    for (i, head) in [&ready, &red, &draft, &unreviewed, &folded]
        .into_iter()
        .enumerate()
    {
        pulls.push(
            json!({"number":i+1,"draft":head==&draft,"base":{"ref":"main"},
            "head":{"sha":head,"ref":"land/train-fixture"}}),
        );
    }
    let script = format!(
        "#!/bin/sh\ncase \"$*\" in
           *required_status_checks*) echo '{{\"checks\":[{{\"context\":\"tests\",\"app_id\":42}}]}}';;
           *pulls*) echo '{}';;
           *compare*{folded}*) echo '{{\"status\":\"behind\"}}';;
           *compare*) echo '{{\"status\":\"ahead\"}}';;
           *check-runs*)
             case \"$*\" in
               *{ready}*) head={ready}; conclusion=success;;
               *{red}*) head={red}; conclusion=failure;;
               *) exit 1;;
             esac
             printf '{{\"check_runs\":[{{\"head_sha\":\"%s\",\"name\":\"tests\",\"status\":\"completed\",\"conclusion\":\"%s\",\"app\":{{\"id\":42}},\"completed_at\":\"{stamp}\"}}]}}' \"$head\" \"$conclusion\";;
           *) exit 1;;
         esac",
        json!(pulls)
    );
    let git = home.path().join("git");
    let gh = home.path().join("gh");
    write_private_executable(git, "#!/bin/sh\necho https://example.test/team/repo.git");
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
    let line = format!("ALARM {ready} 61 min ready #1");
    for _ in 0..2 {
        let pass = command(&["run", "--check", "pr.ready"]);
        assert_eq!(
            pass.lines()
                .filter(|s| s.starts_with("ALARM "))
                .collect::<Vec<_>>(),
            [line.as_str()]
        );
    }
    let inbox = command(&["inbox", "--open", "--json"]);
    let rows: Vec<serde_json::Value> = serde_json::from_str(inbox.lines().last().unwrap()).unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["summary"], line);
}
