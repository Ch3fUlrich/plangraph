#![cfg(unix)]

use pg_worker_core::executable_test_support::write_private_executable;
use serde_json::{json, Value};
use std::{fs, process::Command};

/// Exact accepted heads outside a train alarm once per observation without duplicating inbox rows.
#[test]
fn ready_head_waits_an_hour_and_is_reported_once() {
    let home = tempfile::tempdir().unwrap();
    let ready = "a".repeat(40);
    let red = "b".repeat(40);
    let draft = "c".repeat(40);
    let unreviewed = "d".repeat(40);
    let folded = "e".repeat(40);
    let train = "f".repeat(40);
    let main = "1".repeat(40);
    let young = "2".repeat(40);
    // Keep the fixture well past the threshold regardless of execution speed.
    let since = chrono::Utc::now() - chrono::Duration::hours(2);
    let stamp = since.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let recent = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let recent_green = "3".repeat(40);
    let root = home.path().join(".local/state/plangraph");
    for (i, head) in [&ready, &red, &draft, &folded, &recent_green]
        .into_iter()
        .enumerate()
    {
        let run = root.join(format!("runs/run-fixture{i}"));
        fs::create_dir_all(&run).unwrap();
        fs::write(
            run.join("record.json"),
            json!({"status":"completed","reviews":[{"head":head,"verdict":"ACCEPT",
                "head_acceptance":{"head":head,"accepted_at":since.timestamp(),"seat_runs":["run-seat"]}}]}).to_string(),
        )
        .unwrap();
    }
    let young_run = root.join("runs/run-young");
    fs::create_dir_all(&young_run).unwrap();
    fs::write(
        young_run.join("record.json"),
        json!({"repo":"team/repo","reviews":[{"head":young,"verdict":"ACCEPT",
            "head_acceptance":{"head":young,"accepted_at":chrono::Utc::now().timestamp(),
                "seat_runs":["run-youngseat"]}}]})
        .to_string(),
    )
    .unwrap();
    let answers = home.path().join("answers");
    fs::create_dir(&answers).unwrap();
    fs::write(answers.join("retired.txt"), format!(
        "[served by retired-seat via spawner run run-youngseat, status completed]\nFILES READ: src/lib.rs\nHEAD: {young}\nVERDICT: ACCEPT\n"
    )).unwrap();
    let receipts = root.join("landing/delta-acceptance");
    fs::create_dir_all(&receipts).unwrap();
    fs::write(
        receipts.join(format!("{train}.json")),
        json!({"head":train,"run_id":"run-train","accepted_at":since.timestamp()}).to_string(),
    )
    .unwrap();

    let pulls: Vec<_> = [
        &ready,
        &red,
        &draft,
        &unreviewed,
        &folded,
        &train,
        &recent_green,
    ]
    .into_iter()
    .enumerate()
    .map(|(i, head)| {
        let branch = if head == &train {
            "land/train-fixture"
        } else {
            "lane/fixture"
        };
        json!({"number":i+1,"draft":head==&draft,"base":{"ref":"main"},
                "head":{"sha":head,"ref":branch,"repo":{"full_name":"Team/Repo"}}})
    })
    .collect();
    let detail =
        |head: &str| json!({"head":{"sha":head},"state":"open","mergeable":true,"draft":false});
    let script = format!(
        "#!/bin/sh\ncase \"$*\" in
           *required_status_checks*) echo '{{\"checks\":[{{\"context\":\"tests\",\"app_id\":42}}]}}';;
           *branches/main) echo '{{\"commit\":{{\"sha\":\"{main}\"}}}}';;
           *pulls/1) echo '{}';;
           *pulls/2) echo '{}';;
           *pulls/6) echo '{}';;
           *pulls/7) echo '{}';;
           *pulls[?]*) echo '{}';;
           *compare/{folded}...{main}) echo '{{\"status\":\"ahead\"}}';;
           *compare/*) echo '{{\"status\":\"diverged\"}}';;
           *check-runs*)
             case \"$*\" in
               *{ready}*) head={ready}; conclusion=success; completed={stamp};;
               *{red}*) head={red}; conclusion=failure; completed={stamp};;
               *{train}*) head={train}; conclusion=success; completed={stamp};;
               *{recent_green}*) head={recent_green}; conclusion=success; completed={recent};;
               *) exit 1;;
             esac
             printf '{{\"check_runs\":[{{\"head_sha\":\"%s\",\"name\":\"tests\",\"status\":\"completed\",\"conclusion\":\"%s\",\"app\":{{\"id\":42}},\"completed_at\":\"%s\"}}]}}' \"$head\" \"$conclusion\" \"$completed\";;
           *) exit 1;;
         esac",
        detail(&ready),
        detail(&red),
        detail(&train),
        detail(&recent_green),
        json!(pulls)
    );
    write_private_executable(
        home.path().join("git"),
        "#!/bin/sh\ncase \"$*\" in *'remote get-url origin') echo https://example.test/team/repo.git;; *'rev-parse '*) echo .git;; *) exit 128;; esac",
    );
    write_private_executable(home.path().join("gh"), script);
    let command = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_plangraph"))
            .env_clear()
            .env("PATH", home.path())
            .env("HOME", home.path())
            .env("PLANGRAPH_ENV_FILE", home.path().join("empty.env"))
            .env("PG_LAND_ACCEPT_DIR", &answers)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let expected = [
        (&red, "gate red #2 \"tests\"", json!({"red":[2,"tests"]})),
        (&draft, "draft #3", json!({"draft":3})),
    ];
    let ready_question = format!("READY 1 {ready} since {stamp}: merge?");
    let train_question = format!("READY 6 {train} since {stamp}: merge?");
    for _ in 0..2 {
        let pass = command(&["oversight", "run", "--check", "pr.ready"]);
        assert_eq!(
            pass.lines()
                .filter(|line| line.starts_with("ALARM "))
                .count(),
            3
        );
        assert!(pass.lines().any(|line| line == ready_question), "{pass}");
        assert!(pass.lines().any(|line| line == train_question), "{pass}");
        for (head, suffix, _) in &expected {
            assert!(
                pass.lines()
                    .any(|line| line.starts_with(&format!("ALARM {head} "))
                        && line.ends_with(&format!("min {suffix}"))),
                "{pass}"
            );
        }
        assert!(
            pass.lines()
                .any(|line| line.starts_with(&format!("ALARM {young} "))
                    && line.contains("acceptance no longer counted")),
            "{pass}"
        );
    }
    let inbox = command(&["oversight", "inbox", "--open", "--json"]);
    let rows: Vec<Value> = serde_json::from_str(inbox.lines().last().unwrap()).unwrap();
    assert_eq!(rows.len(), 5, "{rows:?}");
    assert_eq!(
        rows.iter()
            .filter(|row| row["summary"] == ready_question || row["summary"] == train_question)
            .count(),
        2
    );
    assert!(!rows
        .iter()
        .any(|row| row["evidence"]["head"] == recent_green));
    for (head, _, state) in expected {
        let row = rows
            .iter()
            .find(|row| row["evidence"]["head"] == *head)
            .unwrap();
        assert!(row["summary"]
            .as_str()
            .is_some_and(|summary| { summary.starts_with(&format!("ALARM {head} ")) }));
        assert_eq!(row["evidence"]["status"], state);
        assert!(row["evidence"]["age_seconds"].as_i64().unwrap() > 3600);
    }
    let young_row = rows
        .iter()
        .find(|row| row["evidence"]["head"] == young)
        .unwrap();
    assert!(young_row["evidence"]["age_seconds"].as_i64().unwrap() < 3600);
    let request = young_row["evidence"]["review_request"].as_str().unwrap();
    let saved: Value = serde_json::from_slice(&fs::read(request).unwrap()).unwrap();
    assert_eq!(saved["head"], young);
    assert_eq!(saved["repository"], "team/repo");
    assert_eq!(saved["status"], "queued");
    assert_eq!(
        fs::read_dir(root.join("landing/review-queue"))
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
            .count(),
        1
    );
    let waiting = command(&["land-train", "waiting", "--repo", "."]);
    assert!(
        waiting.lines().any(|line| line == train_question),
        "{waiting}"
    );
    assert!(
        waiting
            .lines()
            .any(|line| line.starts_with(&format!("ACCEPTED {recent_green} "))),
        "{waiting}"
    );
    assert!(!waiting.contains(&unreviewed) && !waiting.contains(&folded));
    let digest = command(&["resume-digest", "--role", "overseer"]);
    assert!(
        digest.lines().any(|line| line == ready_question),
        "{digest}"
    );
    assert!(
        digest.lines().any(|line| line == train_question),
        "{digest}"
    );
}
