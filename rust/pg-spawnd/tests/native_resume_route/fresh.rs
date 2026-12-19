use super::*;
use sha2::{Digest, Sha256};

/// Set the authenticated launch request and the prior run for the new owner to read.
fn settle(fixture: &Fixture, mut prior: Value, edit: impl FnOnce(&mut Value)) -> Value {
    let path = fixture.directory.join("native-request.json");
    let mut request: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    edit(&mut request);
    let bytes = serde_json::to_vec(&request).unwrap();
    prior["native_request_sha256"] = json!(format!("{:x}", Sha256::digest(&bytes)));
    fs::write(path, bytes).unwrap();
    fs::write(fixture.directory.join("record.json"), prior.to_string()).unwrap();
    prior
}

/// Run the owner-local fresh resume against the saved request.
fn resume(fixture: &Fixture) -> std::process::Output {
    fixture
        .command()
        .args(["resume", RUN, "--state"])
        .arg(fixture.root.path().join("state"))
        .output()
        .unwrap()
}

/// A model fixture that commits only after it has received the expected continuation.
fn model(fixture: &Fixture, checks: &str) {
    write_executable(
        fixture.root.path().join("bin/codex"),
        format!(
            r#"#!/bin/sh
set -eu
case "$1" in
  sandbox) shift; while [ "$1" != '--' ]; do shift; done; shift; exec "$@";;
  --version) echo 'codex-cli 0.169.0'; exit 0;;
esac
prompt=$(cat)
{checks}
printf '%s\n' continuation > continued.txt
git add continued.txt
git commit -q -m continued -m 'Plan-Item: demo:FIXTURE'
session=new-fixture-session
for arg; do
    if [ "$arg" = resume ]; then session=fixture-session; fi
done
printf '{{"type":"thread.started","thread_id":"%s"}}\n' "$session"
printf '%s\n' '{{"type":"turn.completed","usage":{{"input_tokens":10,"output_tokens":10}}}}'
"#
        ),
    );
}

/// Invalid saved batch shapes return a CLI diagnostic without creating a new owner.
#[test]
fn fresh_resume_refuses_malformed_typed_run_values() {
    let fixture = Fixture::new();
    let runs = fixture.directory.parent().unwrap();
    for payload in [
        json!([]),
        json!("invalid"),
        json!(1),
        json!(true),
        Value::Null,
        json!({}),
        json!({"run": []}),
        json!({"run": "invalid"}),
        json!({"run": 1}),
        json!({"run": true}),
        json!({"run": null}),
    ] {
        let prior = settle(&fixture, fixture.record(), |request| {
            request["prompt"] = json!(format!("PLANGRAPH-BATCH-INPUT-V1\n{payload}"));
        });
        let output = resume(&fixture);
        let reason = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{payload}: {reason}");
        assert_eq!(
            reason.trim(),
            "invalid batch writer run values",
            "{payload}"
        );
        assert!(output.stdout.is_empty(), "{payload}");
        assert_eq!(fixture.record(), prior, "{payload}");
        assert_eq!(fs::read_dir(runs).unwrap().count(), 1, "{payload}");
    }
}

/// Invalid launch records are refused before taking the run's supervisor lock.
#[test]
fn native_launch_refuses_malformed_request_records() {
    let fixture = Fixture::prepare();
    let request = fixture.directory.join("malformed-request.json");
    let launch = fixture.directory.with_file_name("run-malformed");
    fs::create_dir(&launch).unwrap();
    for record in [
        json!([]),
        json!("invalid"),
        json!(1),
        json!(true),
        Value::Null,
    ] {
        let payload = json!({"record_path": launch.join("record.json"), "record": record});
        fs::write(&request, payload.to_string()).unwrap();
        let output = fixture
            .command()
            .arg("native-writer")
            .arg(&request)
            .output()
            .unwrap();
        let reason = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{record}: {reason}");
        assert_eq!(
            reason.trim(),
            "native request record must be an object",
            "{record}"
        );
        assert_eq!(fs::read_dir(&launch).unwrap().count(), 0, "{record}");
    }
}

/// The new owner sees feeder and batch output paths, completed items, and queued steering.
#[test]
fn fresh_resume_relocates_artifacts_and_delivers_only_pending_steering() {
    let fixture = Fixture::new();
    let status = fixture.directory.join("reviews/feeder-status.txt");
    let slices = status.with_extension("slices.json");
    let output_dir = fixture.directory.join("old-output");
    let mut prior = fixture.record();
    fs::write(&status, "DONE demo:FIXTURE recorded previously\n").unwrap();
    let brief = format!(
        "---\nname: batch-writer\n---\nItem key: demo:FIXTURE\n\n# Run values\nWORKTREE: {}\nSTATUS_FILE: `{}`\nSLICES_FILE: `{}`\nOUTPUT_DIR: `{}`\n",
        prior["cwd"].as_str().unwrap(), status.display(), slices.display(), output_dir.display()
    );
    prior["session_id"] = Value::Null;
    prior["manifest"]["brief"] = json!(brief);
    prior["writer_status_path"] = json!(status);
    prior["writer_slices_path"] = json!(slices);
    prior["steer_messages"] = json!([{"id":1,"message":"already delivered"}]);
    let prior = settle(&fixture, prior, |request| {
        request["prompt"] = json!(brief);
        request["card"]["writer_status_path"] = json!(status);
        request["card"]["writer_slices_path"] = json!(slices);
    });
    fs::write(
        fixture.directory.join("steer.json"),
        json!([
            {"id":1,"message":"already delivered","queued_at":"fixture"},
            {"id":2,"message":"pending fixture steering","queued_at":"fixture"}
        ])
        .to_string(),
    )
    .unwrap();
    model(
        &fixture,
        r#"printf '%s' "$prompt" | grep -q 'pending fixture steering'
if printf '%s' "$prompt" | grep -q 'already delivered'; then exit 7; fi
printf '%s' "$prompt" | grep -Fxq "OUTPUT_DIR: \`$PLANGRAPH_OUTPUT_DIR\`"
test -d "$PLANGRAPH_OUTPUT_DIR"
printf '%s\n' continuation > "$PLANGRAPH_OUTPUT_DIR/resume.txt""#,
    );
    let output = resume(&fixture);
    assert!(output.status.success(), "{output:?}");
    let resumed: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        resumed["status"],
        "completed",
        "{resumed:#}\n{}",
        fs::read_to_string(fixture.directory.join("native.log")).unwrap()
    );
    assert_eq!(resumed["steer_messages"].as_array().unwrap().len(), 2);
    assert_eq!(resumed["steer_messages"][0]["id"], 1, "{resumed:#}");
    assert_eq!(resumed["steer_messages"][1]["id"], 2, "{resumed:#}");
    let run = fixture
        .directory
        .parent()
        .unwrap()
        .join(resumed["run_id"].as_str().unwrap());
    let persisted: Value =
        serde_json::from_slice(&fs::read(run.join("record.json")).unwrap()).unwrap();
    assert_eq!(persisted["output_dir"], json!(run.join("output")));
    assert_eq!(persisted["output_export"], json!(run.join("output-export")));
    assert_eq!(
        fs::read_to_string(run.join("output-export/resume.txt")).unwrap(),
        "continuation\n"
    );
    let saved: Value =
        serde_json::from_slice(&fs::read(run.join("native-request.json")).unwrap()).unwrap();
    assert_eq!(saved["record_path"], json!(run.join("record.json")));
    assert_eq!(saved["record"]["run_id"], resumed["run_id"]);
    assert_eq!(saved["record"]["cwd"], resumed["cwd"]);
    assert_ne!(resumed["cwd"], prior["cwd"]);
    let reviews = run.join("reviews");
    assert_eq!(saved["card"]["review_dir"], json!(reviews));
    for (field, name) in [
        ("writer_status_path", "status.txt"),
        ("writer_slices_path", "slices.json"),
    ] {
        assert_eq!(resumed[field], json!(reviews.join(name)), "{field}");
        assert_eq!(saved["card"][field], resumed[field], "{field}");
    }
    for brief in [&saved["prompt"], &resumed["manifest"]["brief"]] {
        let brief = brief.as_str().unwrap();
        for line in [
            format!("WORKTREE: {}", resumed["cwd"].as_str().unwrap()),
            format!("STATUS_FILE: `{}`", reviews.join("status.txt").display()),
            format!("SLICES_FILE: `{}`", reviews.join("slices.json").display()),
            format!("OUTPUT_DIR: `{}`", run.join("output").display()),
        ] {
            assert!(brief.lines().any(|actual| actual == line), "{line}");
        }
    }
    assert_eq!(
        fs::read_to_string(resumed["writer_status_path"].as_str().unwrap()).unwrap(),
        "DONE demo:FIXTURE recorded previously\n"
    );
    assert_eq!(fixture.record(), prior);
}

/// Losing a session while fixing a rejected head still requires CLASS evidence.
#[test]
fn fresh_resume_without_session_enforces_the_rejected_heads_fix_receipt() {
    let fixture = Fixture::new();
    let mut prior = fixture.record();
    let head = prior["final_head"].clone();
    prior["session_id"] = Value::Null;
    prior["manifest"]["brief"] = json!("---\nname: batch-writer\n---\nItem key: demo:FIXTURE");
    prior["review"] = json!({"head":head,"verdict":"REQUEST_CHANGES",
        "text":"HIGH writer.txt:1 Add the fixture evidence"});
    prior["writer_fix_round"] = json!({"reviewed_head":head,"status":"running","class_findings":1});
    fs::write(
        prior["writer_status_path"].as_str().unwrap(),
        "DONE demo:FIXTURE done\n",
    )
    .unwrap();
    settle(&fixture, prior, |_| {});
    model(&fixture, "");
    let output = resume(&fixture);
    let resumed: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(resumed["writer_fix_round"]["reviewed_head"], head);
    assert!(
        resumed["reason"]
            .as_str()
            .unwrap()
            .contains("missing CLASS"),
        "{resumed:#}"
    );
}

/// Reopening the same record allocates a distinct ledger attempt.
#[test]
fn cooperative_resume_advances_the_terminal_ledger_attempt() {
    let fixture = Fixture::new();
    let mut prior = fixture.record();
    prior["landing_resume"] = json!(true);
    // Model the durable receipt boundary before the replacement process starts.
    prior["resume_number"] = json!(4);
    fs::write(fixture.directory.join("record.json"), prior.to_string()).unwrap();
    model(&fixture, "");
    let output = fixture
        .command()
        .arg("writer-resume")
        .arg(fixture.directory.join("record.json"))
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let resumed = fixture.record();
    assert_eq!(resumed["resume_number"], 5);
    assert_eq!(resumed["status"], "completed", "{resumed:#}");
    let ledger = fs::read_to_string(fixture.directory.join("ledger.jsonl")).unwrap();
    let attempts: Vec<_> = ledger
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .map(|row| {
            (
                row["resume_number"].as_u64().unwrap_or(0),
                row["tokens"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(attempts, [(0, 1234), (5, 20)]);
}

/// A missing merge operand is refused before creating a new owner or worktree.
#[test]
fn fresh_resume_requires_the_saved_merge_operand_before_registering_work() {
    let fixture = Fixture::new();
    let prior = settle(&fixture, fixture.record(), |request| {
        request["card"]["merge"] =
            json!({"base":"refs/heads/main","other":"refs/heads/fixture-operand"});
    });
    let output = resume(&fixture);
    assert!(!output.status.success(), "{output:?}");
    let reason = String::from_utf8_lossy(&output.stderr);
    assert!(reason.contains("saved merge operand"), "{reason}");
    assert_eq!(fixture.record(), prior);
    assert_eq!(
        fs::read_dir(fixture.directory.parent().unwrap())
            .unwrap()
            .count(),
        1
    );
}

/// A continued merge uses the source run's pinned commit, even if the card's ref moved.
#[test]
fn fresh_resume_reinstates_the_source_merge_pin() {
    let fixture = Fixture::new();
    let mut prior = fixture.record();
    let base = prior["base_sha"].as_str().unwrap();
    let writer = prior["final_head"].as_str().unwrap();
    let tree = git(&fixture.repo, &["rev-parse", &format!("{writer}^{{tree}}")]);
    let trailer = "Plan-Item: demo:FIXTURE";
    let other = git(
        &fixture.repo,
        &[
            "commit-tree",
            &tree,
            "-p",
            base,
            "-m",
            "operand",
            "-m",
            trailer,
        ],
    );
    let merge = git(
        &fixture.repo,
        &[
            "commit-tree",
            &tree,
            "-p",
            writer,
            "-p",
            &other,
            "-m",
            "resolved merge",
            "-m",
            trailer,
        ],
    );
    git(
        &fixture.repo,
        &[
            "update-ref",
            &format!("refs/plangraph/native/{RUN}/merge-other"),
            &other,
        ],
    );
    git(
        &fixture.repo,
        &["update-ref", "refs/heads/fixture-operand", &merge],
    );
    prior["final_head"] = json!(merge);
    prior["session_id"] = Value::Null;
    settle(&fixture, prior, |request| {
        request["card"]["merge"] =
            json!({"base":"refs/heads/main","other":"refs/heads/fixture-operand"});
    });
    model(&fixture, "");
    let output = resume(&fixture);
    assert!(output.status.success(), "{output:?}");
    let resumed: Value = serde_json::from_slice(&output.stdout).unwrap();
    let run = resumed["run_id"].as_str().unwrap();
    assert_eq!(
        git(
            &fixture.repo,
            &[
                "rev-parse",
                &format!("refs/plangraph/native/{run}/merge-other")
            ]
        ),
        other
    );
}
