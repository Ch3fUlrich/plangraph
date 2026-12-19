#[path = "../../test_support/python.rs"]
mod test_python;

use serde_json::Value;
use std::{
    io::Write,
    process::{Command, Stdio},
};

const SANDBOXED_WRITER_SETTINGS: &str = r#"{"permissions":{"allow":["command(*)","read_file(*)","list_dir(*)","grep_search(*)","find_by_name(*)","write_to_file(*)","replace_file_content(*)","multi_replace_file_content(*)"]},"toolPermission":"proceed-in-sandbox"}"#;

/// Preserve the selected Antigravity harness, Gemini model and stdin carrier.
#[test]
fn agy_dispatch_preserves_the_model_and_stream_json_carrier() {
    use std::process::{Command, Stdio};

    let mut child = Command::new(env!("CARGO_BIN_EXE_plangraph"))
        .args(["routing-policy", "agy-argv"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    serde_json::to_writer(
        child.stdin.take().unwrap(),
        &serde_json::json!({
            "role": "implement", "tool_mode": "tools", "model": "gemini-4-neon-medium",
            "plan": false,
            "review_settings": r#"{"permissions":{"allow":["command(*)","read_file(*)","list_dir(*)","grep_search(*)","find_by_name(*)"]}}"#
        }),
    )
    .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let argv: Vec<String> = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        argv,
        [
            "agy",
            "--mode",
            "accept-edits",
            "--sandbox",
            "--settings",
            SANDBOXED_WRITER_SETTINGS,
            "--model",
            "gemini-4-neon-medium",
            "-p",
            "",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
        ]
    );
}

/// Exercise the legacy routing caller with the Rust policy built by this test.
fn caller(source: &str) -> Value {
    let output = test_python::command()
        .args(["-c", source])
        .env("PLANGRAPH_BIN", env!("CARGO_BIN_EXE_plangraph"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

/// Derive plan mode in the native CLI when the compatibility caller provides only a model.
#[test]
fn agy_cli_derives_review_plan_mode_from_the_model() {
    for (model, expected) in [
        (Some("AgY/Gemini-4-Neon-high"), true),
        (Some("agy/claude-sonnet-5-5-high"), true),
        (Some("claude-opus-5-5-high"), false),
        (None, false),
    ] {
        let mut child = Command::new(env!("CARGO_BIN_EXE_plangraph"))
            .args(["routing-policy", "agy-argv"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(
            child.stdin.take().unwrap(),
            "{}",
            serde_json::json!({
                "role":"review", "tool_mode":"tools", "model":model, "review_settings":"{}"
            })
        )
        .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let argv: Vec<String> = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(
            argv.windows(2).any(|pair| pair == ["--mode", "plan"]),
            expected,
            "{model:?}: {argv:?}"
        );
    }
}

#[test]
fn standalone_agy_has_sandboxed_tools_for_writers_and_researchers() {
    let result = caller(
        r#"
import json
from plangraph.routing_support.clients import build_standalone_fallback_command as command
print(json.dumps({role: command('agy', '', 'agy/gemini-4-hydrogen-high', role=role)
                  for role in ['implement', 'research', 'review']}))
"#,
    );
    for role in ["implement", "research"] {
        let argv = result[role].as_array().unwrap();
        assert!(
            argv.iter().any(|arg| arg == "--sandbox"),
            "{role}: {argv:?}"
        );
        assert!(argv
            .windows(2)
            .any(|pair| pair == ["--mode", "accept-edits"]));
        let settings = argv
            .windows(2)
            .find(|pair| pair[0] == "--settings")
            .unwrap();
        let settings: Value = serde_json::from_str(settings[1].as_str().unwrap()).unwrap();
        assert_eq!(settings["toolPermission"], "proceed-in-sandbox");
        assert!(!argv
            .iter()
            .any(|arg| arg == "--dangerously-skip-permissions"));
    }
    let review = result["review"].as_array().unwrap();
    assert!(review.windows(2).any(|pair| pair == ["--mode", "plan"]));
    assert!(!review.iter().any(|arg| arg == "accept-edits"));
}

#[test]
fn agy_tools_command_uses_plan_only_for_review() {
    let result = caller(
        r#"
import json
from plangraph.routing_support.clients import build_standalone_fallback_command as command
models = ['gemini-4-hydrogen-medium', 'Gemini-4-Hydrogen-medium', 'gemini-4-argon-low',
          'agy/gemini-4-argon-medium', 'claude-sonnet-5-5-high', 'agy/claude-sonnet-5-5-high']
print(json.dumps({role: [command('agy', '', model, role=role) for model in models]
                  for role in ['review', 'implement']}))
"#,
    );
    for (role, mode) in [("review", "plan"), ("implement", "accept-edits")] {
        for row in result[role].as_array().unwrap() {
            let argv = row.as_array().unwrap();
            assert!(argv.windows(2).any(|pair| pair == ["--mode", mode]));
            assert!(!argv
                .iter()
                .any(|arg| arg == "--dangerously-skip-permissions"));
            let settings = argv
                .windows(2)
                .find(|pair| pair[0] == "--settings")
                .unwrap();
            let settings: Value = serde_json::from_str(settings[1].as_str().unwrap()).unwrap();
            if role == "review" {
                let allow = settings["permissions"]["allow"].as_array().unwrap();
                assert!(allow.iter().any(|entry| entry == "command(*)"));
                assert!(allow.iter().any(|entry| entry == "read_file(*)"));
            } else {
                assert!(argv.iter().any(|arg| arg == "--sandbox"));
                assert_eq!(settings["toolPermission"], "proceed-in-sandbox");
                let allow = settings["permissions"]["allow"].as_array().unwrap();
                assert!(allow.iter().any(|entry| entry == "write_to_file(*)"));
            }
        }
    }
}

#[test]
fn standalone_agy_review_legs_without_plan_mode_keep_the_read_allow_list() {
    let result = caller(
        r#"
import json
from plangraph.routing_support.clients import AGY_REVIEW_SETTINGS, build_standalone_fallback_command as command
print(json.dumps(dict(settings=AGY_REVIEW_SETTINGS,
    review=command('agy', '', 'claude-opus-5-5-high', role='review'),
    writer=command('agy', '', 'claude-opus-5-5-high', role='implement'))))
"#,
    );
    let review = result["review"].as_array().unwrap();
    assert_eq!(review[..2], ["agy", "--settings"]);
    assert_eq!(review[2], result["settings"]);
    assert!(!review
        .iter()
        .any(|arg| arg == "--mode" || arg == "--dangerously-skip-permissions"));
    let writer = result["writer"].as_array().unwrap();
    assert_eq!(writer[0], "agy");
    let settings = writer
        .windows(2)
        .find(|pair| pair[0] == "--settings")
        .unwrap();
    assert_eq!(settings[1], SANDBOXED_WRITER_SETTINGS);
}

#[test]
fn bare_agy_opus_uses_stored_quota_instead_of_gateway_discovery() {
    let result = caller(
        r#"
import json
from types import SimpleNamespace
from plangraph.routing_support.leg_state import LegAdapter
visits = []
def snapshot():
    visits.append('gateway')
    return {'claude-haiku-5-5': SimpleNamespace(stale=False, available=True)}
store = SimpleNamespace(leg_status=lambda *args, **kwargs: {'state': 'limited', 'reason': 'quota'})
reader = LegAdapter(store, SimpleNamespace(snapshot=snapshot), ['claude-haiku-5-5'], enabled=True)
states = [reader.leg_status(leg) for leg in ['claude-opus-5-5', 'claude-opus-5-5-high', 'agy/claude-opus-5-5-medium']]
visits_before_gateway = list(visits)
gateway = reader.leg_status('claude-haiku-5-5')
print(json.dumps(dict(states=states, visits_before_gateway=visits_before_gateway,
                      gateway=gateway, visits=visits)))
"#,
    );
    assert_eq!(result["visits_before_gateway"], serde_json::json!([]));
    for state in result["states"].as_array().unwrap() {
        assert_eq!(state["reason"], "quota");
    }
    assert_eq!(result["visits"], serde_json::json!(["gateway"]));
    assert_eq!(result["gateway"]["reason"], "ok");
}

#[test]
fn agy_argv_unchanged_while_preparing_the_stdin_payload() {
    let result = caller(
        r#"
import json
from plangraph.routing_support.clients import build_standalone_fallback_command, launch_stdin_payload
rows = []
for is_nt, prompt in [(True, 'short'), (False, 'x' * 40000)]:
    argv = build_standalone_fallback_command('agy', prompt, 'test')
    before = list(argv)
    payload = launch_stdin_payload(argv, prompt, 'agy.exe', is_nt=is_nt)
    rows.append(dict(before=before, argv=argv, message_matches=json.loads(payload)['message']['content'] == prompt))
print(json.dumps(rows))
"#,
    );
    let expected = serde_json::json!([
        "agy",
        "--mode",
        "accept-edits",
        "--sandbox",
        "--settings",
        SANDBOXED_WRITER_SETTINGS,
        "--model",
        "test",
        "-p",
        "",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json"
    ]);
    for row in result.as_array().unwrap() {
        assert_eq!(row["before"], expected);
        assert_eq!(row["argv"], row["before"]);
        assert_eq!(row["message_matches"], true);
    }
}

#[test]
fn required_review_pair_substitutes_for_every_unavailable_primary() {
    let result = caller(
        r#"
import json
from plangraph.planner.legs import DEFAULT_LEGS, REVIEW_MUSE, REVIEW_SUBQ, REVIEW_DEEPSEEK_GO
from plangraph.planner.seats import required_review_pair
legs = {leg.id: leg for leg in DEFAULT_LEGS}
def selected(ids, reason):
    _, seats, coverage = required_review_pair([legs[i] for i in ids],
        [] if reason is None else [{'leg': REVIEW_SUBQ, 'reason': reason}], {'gpt'})
    return [s.id for s in seats], coverage
print(json.dumps({
    'primary': selected([REVIEW_MUSE, REVIEW_SUBQ, REVIEW_DEEPSEEK_GO], None),
    'missing': [selected([REVIEW_MUSE, REVIEW_DEEPSEEK_GO], reason)
                for reason in [None, 'window_class', 'benchmark_unmeasured', 'review_route_excluded', 'quota']],
    'unfilled': selected([REVIEW_DEEPSEEK_GO], 'window_class'),
}))
"#,
    );
    assert_eq!(
        result["primary"][0],
        serde_json::json!(["opencode-go-muse-ember", "opencode-go-subq-savant"])
    );
    for alternative in result["missing"].as_array().unwrap() {
        assert_eq!(
            alternative[0],
            serde_json::json!(["opencode-go-muse-ember", "opencode-go-deepseek-v4-flash"])
        );
        assert_eq!(alternative[1][1]["covers"], serde_json::json!(["gpt"]));
    }
    assert_eq!(result["unfilled"], serde_json::json!([[], []]));
}

/// Check the native request boundary with one common two-family positive control.
#[test]
fn required_seats_use_route_order_and_canonical_families() {
    use serde_json::json;
    use std::{
        io::Write,
        process::{Command, Stdio},
    };

    for (families, writers, expected) in [
        (json!(["xiaomi", "gpt"]), json!(["google"]), json!([0, 1])),
        (
            json!(["xiaomi", "gpt", "subq"]),
            json!(["google"]),
            json!([0, 1]),
        ),
        (
            json!(["gpt", "openai", "xiaomi"]),
            json!(["google"]),
            json!([0, 2]),
        ),
        (json!(["gpt", "openai"]), json!(["google"]), json!([])),
        (
            json!(["xiaomi", "gpt", "subq"]),
            json!(["openai"]),
            json!([0, 2]),
        ),
        (json!(["xiaomi", "gpt"]), json!(["openai"]), json!([])),
        (
            json!(["", " Unknown ", "xiaomi"]),
            json!(["google"]),
            json!([]),
        ),
        (json!(["xiaomi"]), json!(["google"]), json!([])),
    ] {
        let request = json!({"families": families, "writers": writers});
        let mut child = Command::new(env!("CARGO_BIN_EXE_plangraph"))
            .args(["routing-policy", "required-seats"])
            .env(
                "PYTHONPATH",
                concat!(env!("CARGO_MANIFEST_DIR"), "/../../src"),
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        write!(child.stdin.take().unwrap(), "{request}").unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{request}: {out:?}");
        assert_eq!(
            serde_json::from_slice::<Value>(&out.stdout).unwrap(),
            expected,
            "{request}"
        );
    }
}

/// Reject malformed permission shapes through the public JSON command.
#[test]
fn agy_rejects_invalid_permission_shapes_without_panicking() {
    for settings in ["[]", "1", "\"x\"", r#"{"permissions":[]}"#, "{}"] {
        let mut child = Command::new(env!("CARGO_BIN_EXE_plangraph"))
            .args(["routing-policy", "agy-argv"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(
            child.stdin.take().unwrap(),
            "{}",
            serde_json::json!({
                "role": "implement", "tool_mode": "tools", "review_settings": settings
            })
        )
        .unwrap();
        let output = child.wait_with_output().unwrap();
        assert_eq!(output.status.code(), Some(2), "{settings}: {output:?}");
        assert!(output.stdout.is_empty());
        assert!(
            String::from_utf8_lossy(&output.stderr).starts_with("routing-policy: invalid input")
        );
    }
}

/// The Python adapter must scrub even oversized prompt carriers before native exec.
#[test]
fn agy_native_bridge_does_not_inherit_large_prompt_variables() {
    let result = caller(
        r#"
import json, os, tempfile
from plangraph.routing_support.clients import build_standalone_fallback_command, launch_stdin_payload

prompt = 'review payload\né\n' + 'x' * (200 * 1024)
with tempfile.TemporaryDirectory() as empty:
    os.environ['PATH'] = empty
    for name in ('PrOmPt', 'PROMPT_TEXT', 'PLANGRAPH_TASK_PROMPT', 'prompt_suffix'):
        os.environ[name] = prompt
    argv = build_standalone_fallback_command('agy', prompt, 'gemini-4-hydrogen-medium', role='review')
    assert prompt not in argv
    assert json.loads(launch_stdin_payload(argv, prompt, 'agy'))['message']['content'] == prompt
    print(json.dumps(argv[:3]))
"#,
    );
    assert_eq!(result, serde_json::json!(["agy", "--mode", "plan"]));
}
