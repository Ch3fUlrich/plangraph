#![cfg(unix)]
#[cfg(test)]
#[path = "../../test_support/python.rs"]
mod test_python;

#[path = "common/binary.rs"]
mod binary;
mod common;
#[allow(dead_code)]
#[path = "common/placement.rs"]
mod placement;
use placement::{payload, Fixture};
use serde_json::json;

#[path = "review_quota/muse_receipts.rs"]
mod muse_receipts;

/// A refused Muse review falls through on the same comparison head.
#[test]
fn muse_refusal_moves_the_review_to_the_next_leg() {
    for (diagnostic, refusal) in [
        ("HTTP 429", "muse_usage_limit"),
        ("401 Unauthorized", "muse_auth_required"),
    ] {
        let mut fixture = Fixture::with_muse(&format!(
            "#!/bin/sh\nprintf '%s\\n' '{{\"payload_type\":\"run.terminal.failed\",\"payload\":{{\"terminal\":\"failed\",\"reason\":\"{diagnostic}\"}}}}'\nexit 1\n"
        ));
        let (repo, base, head) = muse_receipts::comparison();
        let first: serde_json::Value =
            serde_json::from_str(include_str!("../muse-leg.json")).unwrap();
        let next = json!({"id":"fallback","harness":"claude","model":"fixture-model","family":"anthropic"});
        let plan = json!({"first_leg":first,"legs":[first,next],"skipped":[]});
        std::fs::write(
            fixture.state.path().join("route"),
            format!("#!/bin/sh\nprintf '%s' '{}'\n", plan),
        )
        .unwrap();
        let answer = json!({"type":"result","is_error":false,"result":"FILES READ: caller.rs\nVERDICT: PASS"});
        let fallback = json!({"argv":["/bin/sh","-c",format!("printf '%s\\n' {}",shell_quote(&answer.to_string()))],
            "cwd":repo.path(),"env":{},"prompt":"review","stdin":"review","warnings":null,"events":null});
        std::fs::write(
            fixture.state.path().join("launch"),
            format!(
                "#!/bin/sh\nprintf '%s' {}\n",
                shell_quote(&fallback.to_string())
            ),
        )
        .unwrap();
        let result = payload(fixture.call("spawn", json!({
            "role":"review","writer_families":["gpt"],"prompt":"review","verbose":true,"wait_seconds":20,
            "card":{"estimate_tokens":1000,"diff_ref":{"repo":repo.path(),"base":base,"head":head}}
        })));
        assert_eq!(result["attempts"][0]["skip_reason"], refusal, "{result}");
        assert_eq!(result["chosen_leg"], bounded_choice(next), "{result}");
        assert_eq!(result["status"], "completed", "{result}");
    }
}

#[test]
fn review_quota_falls_through_without_waiting_and_names_served_model() {
    for (no_fallthrough, ending) in [
        (false, "sleep 120"),
        (true, "sleep 120"),
        (false, "exit 0"),
        (true, "exit 0"),
    ] {
        let mut f = Fixture::new("exit 1", json!("review"), &[]);
        let first = json!({"id":"agy-hydrogen","harness":"agy","model":"gemini-4-hydrogen","family":"google"});
        let next = json!({"id":"sonnet","harness":"claude","model":"claude-sonnet-5-5","family":"anthropic"});
        let plan = json!({"first_leg":first,"legs":[first,{"id":"writer","harness":"codex","model":"gpt-6.2-sol","family":"gpt"},{"id":"unavailable","harness":"missing","model":"unavailable","family":"deepseek"},next],"skipped":[]});
        std::fs::write(
            f.state.path().join("route"),
            format!("#!/bin/sh\nprintf '%s' '{plan}'\n"),
        )
        .unwrap();
        let quota = "RESOURCE_EXHAUSTED (code 429): Individual quota reached";
        let bad = json!({"argv":["/bin/sh","-c",format!("printf '%s' '{quota}' >&2; {ending}")],"cwd":f.state.path(),"env":{},"prompt":"review","stdin":"review","warnings":null,"events":null});
        let good = json!({"argv":["/bin/sh","-c","printf '%s\\n' '{\"type\":\"system\",\"subtype\":\"init\",\"model\":\"claude-sonnet-5-5\"}' '{\"type\":\"result\",\"is_error\":false,\"result\":\"FILES READ: src/lib.rs\\nVERDICT: PASS\"}'"],"cwd":f.state.path(),"env":{},"prompt":"review","stdin":"review","warnings":null,"events":null});
        std::fs::write(f.state.path().join("launch"), format!("#!/bin/sh\nrequest=$(cat)\nprintf '%s' \"$request\" | python3 -c 'import json,sys; assert json.load(sys.stdin)[\"writer_families\"] == [\"openai\"]' || exit 3\ncase \"$request\" in *gemini-4-hydrogen*) printf '%s' '{bad}';; *gpt-6.2-sol*|*unavailable*) exit 1;; *) printf '%s' '{good}';; esac\n").replace(&format!("'{bad}'"), &shell_quote(&bad.to_string())).replace(&format!("'{good}'"), &shell_quote(&good.to_string()))).unwrap();
        let mut r = payload(f.call("spawn", json!({"prompt":"review","card":{"x":1},"role":"review","writer_families":["openai"],"wait_seconds":0,"no_fallthrough":no_fallthrough,"verbose":true})));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !pg_worker_core::run::record::Status::parse(r["status"].as_str().unwrap())
            .unwrap()
            .is_terminal()
        {
            assert!(std::time::Instant::now() < deadline, "{r}");
            std::thread::yield_now();
            r = payload(f.call("status", json!({"run_id":r["run_id"],"verbose":true})));
        }
        assert_eq!(
            r["status"],
            if no_fallthrough {
                "failed"
            } else {
                "completed"
            },
            "{r}"
        );
        let page = pg_worker_core::run::lifecycle::page(f.state.path(), 0).unwrap();
        let rows = page["rows"].as_array().unwrap();
        assert!(rows.iter().any(|row| row["phase"] == "started"));
        assert_eq!(rows.last().unwrap()["status"], r["status"]);
        if !no_fallthrough {
            assert!(rows.iter().any(|row| row["phase"] == "started"
                && row["attempts"]
                    .as_array()
                    .is_some_and(|attempts| attempts.len() > 1)));
        }
        assert!(r["attempts"][0]["skip_reason"]
            .as_str()
            .unwrap()
            .contains(quota));
        assert_eq!(
            r["attempts"].as_array().unwrap().len(),
            if no_fallthrough { 1 } else { 4 }
        );
        assert_eq!(
            std::fs::read_dir(f.state.path().join("runs"))
                .unwrap()
                .count(),
            1
        );
        if !no_fallthrough {
            assert_eq!(r["chosen_leg"], bounded_choice(next));
            assert_eq!(r["served_model"], "claude-sonnet-5-5");
            assert_eq!(r["served_family"], "anthropic");
            assert_eq!(r["attempts"][1]["status"], "skipped");
            assert!(r["attempts"][1]["skip_reason"]
                .as_str()
                .is_some_and(|s| !s.is_empty()));
            assert_eq!(r["attempts"][3]["served_model"], r["served_model"]);
            assert!(r["reason"].is_null());
            let seat = std::path::Path::new(r["seat_dir"].as_str().unwrap());
            assert_eq!(
                std::fs::read_to_string(seat.join("review.txt")).unwrap(),
                "FILES READ: src/lib.rs\nVERDICT: PASS"
            );
            let run = seat.parent().unwrap();
            assert!(std::fs::read_to_string(run.join("live-attempt-1.log"))
                .unwrap()
                .contains(quota));
        }
    }
}
/// The native supervisor records the catalog's default limits on each chosen review leg.
fn bounded_choice(mut leg: serde_json::Value) -> serde_json::Value {
    leg["review_limits"] = json!({"max_changed_lines":400, "wall_clock_seconds":2700});
    leg
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

#[path = "review_quota/provider_order.rs"]
mod provider_order;

#[test]
fn python_review_quota_on_clean_exit_is_still_a_refusal() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let out = test_python::command()
        .current_dir(&root).env("PYTHONPATH", root.join("src"))
        .args(["-c", r#"
from types import SimpleNamespace as NS
from plangraph.spawner.exit_outcome import fallthrough_reason
from plangraph.spawner.env_redact import early_refusal
from plangraph.routing_support.leg_state import LegStateStore
from pathlib import Path
from tempfile import TemporaryDirectory
quota = 'RESOURCE_EXHAUSTED (code 429): Individual quota reached'
with TemporaryDirectory() as tmp:
    service = NS(leg_reader=LegStateStore(Path(tmp) / 'legs.sqlite'))
    job = NS(stdout='', stderr=quota, exit_code=0, status='completed', events=[])
    record = dict(role='review')
    reason = fallthrough_reason(service, NS(model='gemini-4-hydrogen', harness='agy'), job, record)
    assert reason and quota in reason, (reason, record)
    assert early_refusal(quota) == quota
    import asyncio
    from plangraph.spawner.run_refusal import RefusalGate
    event = asyncio.Event()
    gate = RefusalGate(event, NS(role='review', start_time=0), lambda text: text)
    gate.candidate(quota, 120)
    assert event.is_set() and gate.job.refusal == quota

# The same-run fallthrough replay needs pytest fixtures: tests/test_spawner_seat_fallthrough.py::test_review_quota_on_clean_exit_falls_through_in_the_same_run.
"#]).output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn keeper_counts_the_substitute_as_one_review() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let out = test_python::command()
        .current_dir(&root).env("PYTHONPATH", root.join("src"))
        .args(["-c", r#"
from plangraph.keeper.evidence_spawner import SpawnerRecordAdapter
from pathlib import Path
from tempfile import TemporaryDirectory
from copy import deepcopy
head = 'a' * 40
with TemporaryDirectory() as tmp:
    directory = Path(tmp)
    (directory / 'host' / 'run-quota').mkdir(parents=True)
    adapter = SpawnerRecordAdapter(directory)
    final = dict(status='completed', served_model='claude-sonnet-5-5', served_family='anthropic',
                 stdout_tail='TEST_GAMING: no\nVERDICT: PASS\n')
    record = dict(run_id='run-quota', host='host', item_key='project:item', role='review',
                  served_model=final['served_model'], served_family='anthropic', status='completed', exit_code=0,
                  completion=dict(head_sha=head, finish_reason='end_turn'), stdout_tail=final['stdout_tail'],
                  attempts=[dict(status='failed', stderr_tail='RESOURCE_EXHAUSTED (code 429): Individual quota reached'), final])
    adapter.record = lambda *_: record
    seats = adapter.review_seats(dict(key='project:item', run_ids='["run-quota"]'), head, '')
    assert len(seats) == 1 and seats[0]['model'] == final['served_model'], seats
    for quota in ['quota reached', 'spinner\rRESOURCE_EXHAUSTED (code 429): Individual quota reached', 'HTTP 429: slow down', 'Error: provider quota refusal',
                  '{"autoos_provider_response":{"status":429}}']:
        record['attempts'][0]['stderr_tail'] = quota
        assert len(adapter.review_seats(dict(key='project:item', run_ids='["run-quota"]'), head, '')) == 1
    for bad in [dict(status='completed'), dict(status='failed', stderr_tail='transport error'),
                dict(status='failed', stdout_tail='I tested HTTP 429 quota reached'),
                dict(status='failed', stderr_tail='resource_exhausted was handled; rate limit resets in 5m')]:
        record['attempts'][0] = bad
        try:
            adapter.review_seats(dict(key='project:item', run_ids='["run-quota"]'), head, '')
        except ValueError:
            pass
        else:
            raise AssertionError('non-quota prior attempt was counted as one review')
"#]).output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn review_diff_only_accept_consumes_an_attempt() {
    let mut f = Fixture::new("exit 1", json!("review"), &[]);
    let first =
        json!({"id":"first","harness":"claude","model":"claude-first","family":"anthropic"});
    let next = json!({"id":"next","harness":"claude","model":"claude-other","family":"google"});
    let plan = json!({"first_leg":first,"legs":[first,next],"skipped":[]});
    std::fs::write(
        f.state.path().join("route"),
        format!(
            "#!/bin/sh\nprintf '%s' {}\n",
            shell_quote(&plan.to_string())
        ),
    )
    .unwrap();
    let launch = |text: &str| {
        let frame = json!({"type":"result","is_error":false,"result":text});
        json!({"argv":["/bin/sh","-c",format!("printf '%s\\n' {}", shell_quote(&frame.to_string()))],
               "cwd":f.state.path(),"env":{},"prompt":"review","stdin":"review"})
    };
    let bad = launch("FILES READ: diff only\nVERDICT: ACCEPT");
    let good = launch("FILES READ: src/lib.rs\nVERDICT: ACCEPT");
    std::fs::write(
        f.state.path().join("launch"),
        format!(
            "#!/bin/sh\nrequest=$(cat)\ncase \"$request\" in *claude-first*) printf '%s' {};; *) printf '%s' {};; esac\n",
            shell_quote(&bad.to_string()),
            shell_quote(&good.to_string())
        ),
    )
    .unwrap();
    let result = payload(f.call(
        "spawn",
        json!({"prompt":"review","card":{"x":1},"role":"review","writer_families":["openai"],"wait_seconds":10,"verbose":true}),
    ));
    assert_eq!(
        result["attempts"][0]["skip_reason"],
        "no_verdict: files_read_missing"
    );
    assert_eq!(result["chosen_leg"], bounded_choice(next));
}

#[test]
fn ordinary_smart_review_without_a_verdict_starts_the_weak_pair_after_its_alternate() {
    let mut f = Fixture::with_launch_scratch("exit 1", json!("review"), &[]);
    let leg = |id, model, family| json!({"id":id,"harness":"claude","model":model,"family":family});
    let first = leg("agy-gemini-4-hydrogen-high", "fixture-first", "google");
    let alternate = leg("agy-gemini-4-argon-medium", "fixture-alternate", "google");
    let deepseek = leg(
        "opencode-go-deepseek-v4-flash",
        "fixture-deepseek",
        "deepseek",
    );
    let muse = leg("opencode-go-muse-ember", "fixture-muse", "muse");
    let plan = json!({
        "first_leg":first, "legs":[first,alternate,deepseek,muse], "review_seats":[first],
        "smart_review_candidates":[first["id"],alternate["id"]], "reasons":["smart_review_seat"]
    });
    std::fs::write(
        f.state.path().join("route"),
        format!(
            "#!/bin/sh\nprintf '%s' {}\n",
            shell_quote(&plan.to_string())
        ),
    )
    .unwrap();
    let launch = |text, exit_code| {
        let frame = json!({"type":"result","is_error":false,"result":text});
        json!({"argv":["/bin/sh","-c",format!("printf '%s\\n' {}; exit {exit_code}", shell_quote(&frame.to_string()))],
               "cwd":f.state.path(),"env":{"CLAUDE_CODE_TMPDIR":"__scratch__","CARGO_TARGET_DIR":"__scratch__/cargo-target"},"prompt":"review","stdin":"review"})
    };
    let nonzero = launch("Findings without a verdict", 1);
    let no_verdict = launch("Findings without a verdict", 0);
    let good = launch("FILES READ: src/lib.rs\nVERDICT: REQUEST_CHANGES", 0);
    std::fs::write(
        f.state.path().join("launch-adapter"),
        format!(
            r#"#!/bin/sh
request=$(cat)
run=$(printf '%s' "$request" | sed -nE 's/.*"run_id"[[:space:]]*:[[:space:]]*"(run-[a-zA-Z0-9]+)".*/\1/p')
test -n "$run" || exit 2
case "$request" in
  *fixture-first*) slot=first; spec={};;
  *fixture-alternate*) slot=alternate; spec={};;
  *) slot=weak; spec={};;
esac
scratch={}/launch/"$run"/plangraph-claude-review-"$slot"
mkdir -p "$scratch/cargo-target"
printf 'scratch retained' > "$scratch/keep"
printf 'target reclaimed' > "$scratch/cargo-target/fixture"
printf '%s' "$spec" | sed "s|__scratch__|$scratch|g"
"#,
            shell_quote(&nonzero.to_string()), shell_quote(&no_verdict.to_string()), shell_quote(&good.to_string()),
            shell_quote(f.state.path().to_str().unwrap()),
        ),
    ).unwrap();
    let result = payload(f.call("spawn", json!({
        "prompt":"review","card":{"x":1},"role":"review","writer_families":["claude"],"wait_seconds":10,"verbose":true
    })));
    assert_eq!(result["status"], "failed", "{result}");
    assert_eq!(result["attempts"].as_array().unwrap().len(), 2, "{result}");
    assert_eq!(result["attempts"][1]["leg"]["id"], alternate["id"]);
    for slot in ["first", "alternate"] {
        let scratch = f
            .state
            .path()
            .join("launch")
            .join(result["run_id"].as_str().unwrap())
            .join(format!("plangraph-claude-review-{slot}"));
        assert_eq!(
            std::fs::read_to_string(scratch.join("keep")).unwrap(),
            "scratch retained"
        );
        assert!(
            !scratch.join("cargo-target").exists(),
            "retained target for {slot}"
        );
    }
    let group = &result["seat_fallback"];
    assert!(group["seat_group"].as_str().is_some(), "{result}");
    let spawned: Vec<_> = group["groups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["run_id"].clone())
        .collect();
    assert_eq!(spawned.len(), 2, "{group}");
    let mut actual = Vec::new();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    for run_id in spawned {
        let child = loop {
            let child = payload(f.call("status", json!({"run_id":run_id,"verbose":true})));
            if pg_worker_core::run::record::Status::parse(child["status"].as_str().unwrap())
                .unwrap()
                .is_terminal()
            {
                break child;
            }
            assert!(std::time::Instant::now() < deadline, "{child}");
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        assert_eq!(child["status"], "completed", "{child}");
        actual.push(child["plan"]["first_leg"]["id"].clone());
    }
    assert_eq!(actual, [muse["id"].clone(), deepseek["id"].clone()]);
}

#[path = "review_quota/bounded.rs"]
mod bounded_failover;
