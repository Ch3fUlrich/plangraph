#![cfg(unix)]
#[cfg(test)]
#[path = "../../test_support/python.rs"]
mod test_python;

#[path = "common/binary.rs"]
mod binary;
mod common;
use common::{ChildGuard, McpClient, TempDir};
use serde_json::{json, Value};
use std::{path::Path, process::Command};

fn git(dir: &Path, args: &[&str]) -> String {
    let output = pg_worker_core::git_test_support::command(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().into()
}
fn executable(path: &Path, text: &str) {
    pg_worker_core::executable_test_support::write_private_executable(path, text);
}
fn payload(reply: &Value) -> Value {
    serde_json::from_str(
        reply["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("{reply}")),
    )
    .unwrap()
}
#[test]
fn review_kind_spawns_a_stamped_repository_review_and_records_it() {
    run_review(false, None, "on");
}
#[test]
fn agy_cli_selects_and_binds_antigravity_sonnet() {
    run_review(false, Some("agy"), "on");
}
#[test]
fn claude_cli_selects_the_subscription_sonnet_from_the_same_route() {
    run_review(false, Some("claude"), "on");
}
#[test]
fn quota_retry_between_agy_models_keeps_stamped_cli_provenance() {
    run_review(true, None, "on");
}
#[test]
fn quota_retry_from_other_transport_prepares_sonnet_cli_review() {
    run_review(true, Some("claude"), "on");
}
#[test]
fn stamped_cli_reviews_keep_their_transport_with_inline_rollout_off_or_shadow() {
    for mode in ["off", "shadow"] {
        run_review(false, None, mode);
        run_review(true, None, mode);
        run_review(true, Some("claude"), mode);
    }
}
fn run_review(retry: bool, sonnet_harness: Option<&str>, mode: &str) {
    let state = TempDir::new();
    let repo = state.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    let commit = |message: &str| {
        git(
            &repo,
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.test",
                "commit",
                "--allow-empty",
                "-qm",
                message,
            ],
        )
    };
    commit("base");
    // The reviewed range must change something: an empty diff_ref is refused as empty_diff.
    std::fs::write(repo.join("changed.txt"), "change\n").unwrap();
    git(&repo, &["add", "changed.txt"]);
    commit("fixture");
    let head = git(&repo, &["rev-parse", "HEAD"]);
    let hydrogen = json!({"id":"agy-gemini-4-hydrogen-high", "model":"gemini-4-hydrogen-high", "harness":"agy", "family":"gemini"});
    let agy_sonnet = json!({"id":"agy-claude-sonnet-5-5-high", "model":"claude-sonnet-5-5-high", "harness":"agy", "family":"claude"});
    let claude_sonnet = json!({"id":"claude-sonnet-5-5-high", "model":"claude-sonnet-5-5-high", "harness":"claude", "family":"claude"});
    let subscription = sonnet_harness == Some("claude");
    let leg = match sonnet_harness {
        Some("agy") => agy_sonnet.clone(),
        Some("claude") => claude_sonnet.clone(),
        None if retry => {
            json!({"id":"agy-gemini-4-neon-high", "model":"gemini-4-neon-high", "harness":"agy", "family":"gemini"})
        }
        None => hydrogen.clone(),
        Some(harness) => panic!("unexpected Sonnet harness {harness}"),
    };
    let legs = if retry && subscription {
        vec![
            json!({"id":"free", "model":"free", "harness":"free", "family":"deepseek"}),
            leg.clone(),
        ]
    } else if retry {
        vec![hydrogen, leg.clone()]
    } else if sonnet_harness.is_some() {
        vec![agy_sonnet, claude_sonnet]
    } else {
        vec![leg.clone()]
    };
    let tests = if sonnet_harness.is_some() {
        "TESTS: cargo test -p fixture: ok\n"
    } else {
        ""
    };
    let response = format!("No findings in changed.txt:1.\nFILES READ: changed.txt\n{tests}HEAD: {head}\nVERDICT: PASS\nTEST_GAMING: no\n");
    let frame = if subscription {
        format!(
            "{}\n{}",
            json!({"type":"system", "subtype":"init", "model":"claude-sonnet-5-5-high"}),
            json!({"type":"result", "is_error":false, "result":response})
        )
    } else {
        json!({"event":"result", "result":{"status":"SUCCESS", "response":response}}).to_string()
    };
    let program = state.path().join("reviewer");
    let isolation_checks = if subscription {
        String::new()
    } else {
        format!("test \"$PWD\" != '{}' || exit 2\ntest \"$(git rev-parse HEAD)\" = '{head}' || exit 3\ntest -z \"$(git remote)\" || exit 4\ncase \"$*\" in *'command(*)'*) ;; *) exit 5;; esac\n", repo.display())
    };
    executable(
        &program,
        &format!("#!/bin/sh\n{isolation_checks}cat >/dev/null\nprintf '%s\\n' '{frame}'\n"),
    );
    let route = state.path().join("route");
    executable(
        &route,
        &format!(
            "#!/bin/sh\nprintf '%s' '{}'\n",
            json!({"first_leg":legs[0], "legs":legs})
        ),
    );
    let launch = state.path().join("launch");
    let spec = json!({"argv":[program, "--input-format", "stream-json"], "cwd":repo, "env":{}, "stdin":format!("{}\n", json!({"event":"user", "message":{"role":"user", "content":"review"}})), "prompt":"review"});
    let bad = json!({"argv":["/bin/sh", "-c", "echo 'RESOURCE_EXHAUSTED (code 429): Individual quota reached' >&2; exit 1"],
        "cwd":repo, "env":{}, "stdin":"review", "prompt":"review"});
    let quote = |v: &Value| format!("'{}'", v.to_string().replace('\'', "'\\''"));
    let launch_text = if retry {
        format!("#!/bin/sh\nrequest=$(cat)\ncase \"$request\" in *{}*) printf '%s' {};; *) printf '%s' {};; esac\n",
            leg["model"].as_str().unwrap(), quote(&spec), quote(&bad))
    } else {
        format!("#!/bin/sh\ncat >/dev/null\nprintf '%s' {}\n", quote(&spec))
    };
    executable(&launch, &launch_text);
    let socket = state.path().join("socket");
    let child = Command::new(binary::spawnd())
        .args(["serve", "--no-scope", "--socket"])
        .arg(&socket)
        .arg("--state")
        .arg(state.path())
        .env("PG_SPAWND_ADAPTER", &route)
        .env("PG_SPAWND_LAUNCH_CMD", &launch)
        .env("PLANGRAPH_RELIABILITY_LEG_REF", "on")
        .env("PLANGRAPH_RELIABILITY_INLINE_REVIEW_DIFF", mode)
        .spawn()
        .unwrap();
    let _guard = ChildGuard { child };
    let mut client = McpClient::connect(&socket);
    client.set_response_timeout(std::time::Duration::from_secs(45));
    client.initialize();
    let mut request = json!({"name":"plangraph_agent_spawn", "arguments":{
        "role":"review", "writer_families":["openai"], "prompt":"review",
        "card":{"item_key":"demo:AGY", "item_keys":["demo:AGY", "demo:SECOND"], "estimate_tokens":1000, "cwd":repo, "diff_ref":{"repo":repo, "base":"HEAD~1", "head":head}, "effort_decision":"D-42"}, "wait_seconds":20, "verbose":true
    }});
    if subscription {
        request["arguments"]["card"]
            .as_object_mut()
            .unwrap()
            .remove("diff_ref");
        request["arguments"]["card"]["head_sha"] = json!(head);
    }
    if !retry {
        request["arguments"]["leg"] = json!(if subscription {
            "claude-cli"
        } else {
            "agy-cli"
        });
        let missing_stamp = client.request("tools/call", request.clone());
        assert!(
            missing_stamp["error"]["message"]
                .as_str()
                .is_some_and(|s| s.contains("fast-checks stamp")),
            "{missing_stamp}"
        );
    }
    let stamps = repo.join(".git/fast-checks");
    std::fs::create_dir(&stamps).unwrap();
    std::fs::write(stamps.join(&head), "green").unwrap();
    let reply = client.request("tools/call", request);
    let record = payload(&reply);
    assert_eq!(record["status"], "completed", "{reply}");
    assert_eq!(record["head_sha"], head);
    assert_eq!(record["item_key"], "demo:AGY");
    assert_eq!(record["request_side_model"], leg["model"]);
    assert_eq!(record["verdict"], "pass");
    assert_eq!(record["chosen_leg"]["id"], leg["id"]);
    if sonnet_harness == Some("agy") {
        assert_eq!(record["review_binding"]["head_sha"], head);
        assert_eq!(
            record["completion"]["review_binding"],
            record["review_binding"]
        );
    }
    assert_eq!(record["cwd"], json!(repo));
    if !subscription {
        let clone = Path::new(record["review_checkout"].as_str().unwrap());
        assert_ne!(clone, repo);
        assert!(!clone.exists(), "completed review must clean up its clone");
    }
    let attempts = record["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), if retry { 2 } else { 1 });
    let final_attempt = attempts.last().unwrap();
    assert_eq!(final_attempt["status"], "completed");
    assert_eq!(final_attempt["leg"]["id"], leg["id"]);
    for provenance in [&record, final_attempt] {
        if subscription {
            assert_eq!(provenance.get("witness_kind"), Some(&json!("cli_reported")));
            assert_eq!(provenance["served_model"], leg["model"]);
            assert_eq!(provenance["served_family"], "anthropic");
        } else {
            assert_eq!(provenance.get("witness_kind"), Some(&Value::Null));
            assert_eq!(provenance["served_model"], "unwitnessed");
            assert_eq!(provenance["served_family"], "unwitnessed");
        }
    }
    let run_dir = Path::new(record["seat_dir"].as_str().unwrap())
        .parent()
        .unwrap();
    let saved: Value =
        serde_json::from_slice(&std::fs::read(run_dir.join("record.json")).unwrap()).unwrap();
    assert_eq!(saved["head_sha"], head);
    assert_eq!(saved["item_key"], "demo:AGY");
    assert_eq!(saved["item_keys"], json!(["demo:AGY", "demo:SECOND"]));
    assert_eq!(saved["given_writer_families"], json!(["openai"]));
    assert_eq!(saved["effort_decision"], "D-42");
    let prompt = std::fs::read_to_string(run_dir.join("prompt.txt")).unwrap();
    assert!(prompt.contains(&format!("Read-only repository review of HEAD {head}")));
    let live_log = std::fs::read_to_string(run_dir.join("live.log")).unwrap();
    let review_txt = std::fs::read_to_string(run_dir.join("seat/review.txt")).unwrap();
    for text in [
        record["stdout_tail"].as_str().unwrap(),
        live_log.as_str(),
        review_txt.as_str(),
    ] {
        assert!(text.contains(&format!("HEAD: {head}")), "{text}");
    }
    assert!(!prompt.contains("<!-- PLANGRAPH INLINE DIFF BEGIN -->"));
    if subscription {
        assert!(!prompt.contains("INLINE_REVIEW_DIFF"));
    }
    let record_file = state.path().join("finished.json");
    std::fs::write(&record_file, record.to_string()).unwrap();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let checked = test_python::command()
        .current_dir(&root)
        .env("PYTHONPATH", root.join("src"))
        .arg("-c")
        .arg(
            r#"
import json, sys
from pathlib import Path
from plangraph.keeper.evidence_spawner import SpawnerRecordAdapter
record = json.loads(Path(sys.argv[1]).read_text())
root = Path(sys.argv[2]) / 'mirror'
(root / record['host'] / record['run_id']).mkdir(parents=True)
adapter = SpawnerRecordAdapter(root)
adapter.record = lambda *_: record
item = dict(key='demo:AGY', run_ids=json.dumps([record['run_id']]))
subscription = sys.argv[3] == 'claude'
for allow_cli_reported in (True, False):
    try:
        seats = adapter.review_seats(
            item, record['head_sha'], '', allow_cli_reported=allow_cli_reported
        )
    except ValueError as exc:
        assert not (subscription and allow_cli_reported), str(exc)
        reason = ('CLI seat is not permitted or complete' if subscription
                  else 'review is not a passing witnessed seat')
        assert reason in str(exc), str(exc)
    else:
        assert subscription and allow_cli_reported, 'seat admitted without serving evidence or permission'
        assert len(seats) == 1
"#,
        )
        .arg(record_file)
        .arg(state.path())
        .arg(leg["harness"].as_str().unwrap())
        .output()
        .unwrap();
    assert!(
        checked.status.success(),
        "{}",
        String::from_utf8_lossy(&checked.stderr)
    );
}
