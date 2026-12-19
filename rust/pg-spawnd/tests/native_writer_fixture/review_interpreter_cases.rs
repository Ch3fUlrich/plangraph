use super::{
    super::{finished_resume, write_review_registry, Fixture, RUN},
    runs::{command, fresh, mode},
};
use serde_json::Value;
use std::fs;

/// Test inventory selection is part of both writer and reviewer brief rendering.
#[test]
fn brief_test_inventory_uses_admitted_interpreter() {
    let fixture = Fixture::prepare();
    let tools = fixture.repo.join("tools");
    fs::create_dir(&tools).unwrap();
    fs::write(tools.join("preflight.py"), "").unwrap();
    let record = fresh(&fixture, command(&fixture));
    assert_eq!(record["review"]["verdict"], "ACCEPT", "{record:#}");
    let trace = fs::read_to_string(fixture.root.path().join("managed/trace")).unwrap();
    assert!(
        trace.lines().filter(|line| *line == "brief-tests").count() >= 2,
        "{trace}"
    );
}

/// An independent late finisher resolves the owning host's interpreter for a legacy writer.
#[test]
fn late_group_finisher_resolves_legacy_interpreter() {
    let fixture = Fixture::prepare();
    let state = fixture.root.path().join("state");
    let head = "a".repeat(40);
    let group = format!("seats-{}", "b".repeat(32));
    let id = "run-lateseat";
    let writer = fixture.directory.join("record.json");
    let pending = fixture.directory.join("late.pending.json");
    let seat_dir = state.join("runs").join(id);
    let groups = state.join("seat-groups");
    fs::create_dir_all(&seat_dir).unwrap();
    fs::create_dir(&groups).unwrap();
    let leg = serde_json::json!({
        "id":"claude-sonnet-5-5-high", "family":"anthropic", "harness":"claude", "tool_mode":"tools"
    });
    fs::write(
        seat_dir.join("record.json"),
        serde_json::json!({
            "run_id":id, "role":"review", "status":"completed", "head_sha":head, "exit_code":0,
        "host":"fixture-review", "chosen_leg":leg, "plan":{"legs":[leg]},
            "stdout_tail":format!("FILES READ: writer.txt\nTESTS: cargo test -p fixture — 1 passed\nHEAD: {head}\nVERDICT: ACCEPT"),
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        groups.join(format!("{group}.json")),
        serde_json::json!({
            "seat_group":group, "runs":[id],
        })
        .to_string(),
    )
    .unwrap();
    let saved_request = serde_json::json!({
        "run_id":id, "writer_run_id":RUN, "head":head, "expected_end":9999999999u64,
        "changed_paths":["writer.txt"], "writer_families":["openai"],
        "group":{"seat_group":group, "seats":[{"run_id":id}]},
        "review_python":{"program":"untrusted-request-value"},
    });
    let mut saved_writer = serde_json::json!({
        "run_id":RUN, "run_kind":"native-codex", "repo":fixture.repo,
        "tool_path":fixture.tool_path(), "final_head":head, "review_python":{"program":"invalid-pin"},
    });
    let finish = || {
        command(&fixture)
            .arg("finish-late-review")
            .arg(&state)
            .arg(&pending)
            .output()
            .unwrap()
    };
    fs::write(&writer, saved_writer.to_string()).unwrap();
    fs::write(&pending, saved_request.to_string()).unwrap();
    let output = finish();
    assert!(!output.status.success(), "{output:?}");
    assert!(
        pending.is_file(),
        "a bad writer pin retired the pending evidence"
    );
    for null in [false, true] {
        saved_writer
            .as_object_mut()
            .unwrap()
            .remove("review_python");
        if null {
            saved_writer["review_python"] = Value::Null;
        }
        fs::write(&writer, saved_writer.to_string()).unwrap();
        fs::write(&pending, saved_request.to_string()).unwrap();
        let output = finish();
        assert!(output.status.success(), "{output:?}");
        assert!(!pending.exists());
        let receipt = fs::read_to_string(pending.with_extension("txt")).unwrap();
        assert!(receipt.trim_end().ends_with("VERDICT: ACCEPT"), "{receipt}");
    }
}

/// A resumed writer uses its saved pin or its owning host's legacy registry entry.
pub(super) fn check_resumed_interpreter() {
    for legacy in [false, true] {
        let fixture = Fixture::prepare();
        let program = fixture.root.path().join("managed/bin/python");
        let mut launch = command(&fixture);
        launch.env("PG_SPAWND_PYTHON", &program);
        let mut prior = fresh(&fixture, launch);
        assert_eq!(
            prior["review_python"]["program"],
            serde_json::json!(program)
        );
        let saved_pin = prior["review_python"].clone();
        if legacy {
            prior.as_object_mut().unwrap().remove("review_python");
            fs::write(fixture.directory.join("record.json"), prior.to_string()).unwrap();
        } else {
            let different_home = fixture.root.path().join("alternate");
            let alternate = super::install(&different_home);
            write_review_registry(fixture.root.path(), &fixture.repo, &alternate);
        }
        fixture.expire_start_window();
        let resumed = fixture.resume_with(command(&fixture), &fixture.request());
        assert_eq!(resumed["ok"], true, "{resumed:#}");
        let record = finished_resume(&fixture);
        assert_eq!(record["review"]["verdict"], "ACCEPT", "{record:#}");
        assert_eq!(record["review_python"]["program"], saved_pin["program"]);
        assert!(!fixture.root.path().join("alternate/managed/trace").exists());
    }
    for (resuming, broken) in [(false, false), (false, true), (true, false), (true, true)] {
        let fixture = Fixture::prepare();
        let prior = resuming.then(|| {
            let record = fresh(&fixture, command(&fixture));
            assert_eq!(record["review"]["verdict"], "ACCEPT", "{record:#}");
            fixture.expire_start_window();
            record
        });
        let log = fixture.directory.join("native.log");
        let prior_log = fs::read(&log).ok();
        if broken {
            mode(&fixture, "broken_imports");
        } else {
            fs::remove_file(fixture.root.path().join("managed/bin/python")).unwrap();
        }
        let reason = if let Some(prior) = prior {
            let ack = fixture.resume_with(command(&fixture), &fixture.request());
            assert_ne!(ack["ok"], true, "{ack:#}");
            let current = fixture.record();
            assert_eq!(current["final_head"], prior["final_head"]);
            assert_eq!(current["resume_number"], prior["resume_number"]);
            ack["error"]
                .as_str()
                .or_else(|| ack["reason"].as_str())
                .unwrap_or_else(|| panic!("{ack:#}"))
                .to_owned()
        } else {
            let record = fresh(&fixture, command(&fixture));
            assert!(record["ended"].is_number());
            assert!(record["session_id"].is_null());
            record["reason"].as_str().unwrap().to_owned()
        };
        assert!(
            reason.contains("review_interpreter_unavailable"),
            "{reason}"
        );
        if broken {
            assert!(
                reason.contains("ImportError: missing fixture module"),
                "{reason}"
            );
        }
        assert_eq!(fs::read(log).ok(), prior_log);
        super::runs::assert_place_released(&fixture);
    }
}
