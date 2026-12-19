#[cfg(unix)]
mod common;
#[path = "../../test_support/python.rs"]
mod test_python;

use pg_worker_core::executable_test_support::write_executable;
use serde_json::{json, Value};

fn planner(script: &str) -> Value {
    let policy = test_python::cargo_binary("plangraph").expect("build the routing policy CLI");
    let output = test_python::command()
        .env("PLANGRAPH_BIN", policy)
        .env_remove("PLANGRAPH_ROUTE_POLICY")
        .args(["-c", script])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn claude_effort_roles_and_explicit_only_options_follow_the_declared_policy() {
    let output = planner(
        r#"
import json
from plangraph.planner.legs import explicit_only_skips, spawnable_legs
prefixes = ('agy-claude-sonnet-5-5-', 'agy-claude-opus-5-5-')
print(json.dumps({
    'roles': {l.id: l.roles for l in spawnable_legs() if l.id.startswith(prefixes)},
    'explicit': {role: sorted(s['leg'] for s in explicit_only_skips(role) if s['leg'].startswith(prefixes))
                 for role in ('implement', 'review')},
}))
"#,
    );
    let mut expected_roles = serde_json::Map::new();
    let mut explicit = Vec::new();
    for model in ["opus", "sonnet"] {
        for effort in ["high", "low", "medium"] {
            let id = format!("agy-claude-{model}-5-5-{effort}");
            let roles = if effort == "high" {
                json!(["implement", "review", "orchestrate", "research"])
            } else {
                explicit.push(id.clone());
                json!(["review", "implement"])
            };
            expected_roles.insert(id, roles);
        }
    }
    assert_eq!(output["roles"], Value::Object(expected_roles));
    assert_eq!(
        output["explicit"],
        json!({"implement":explicit,"review":explicit})
    );
}

#[test]
fn quota_admits_claude_spares_without_replacing_required_review_seats() {
    let output = planner(
        r#"
import json
from plangraph.planner.route_policy import RoutePolicy
from plangraph.planner.routing import plan_spawn

sol = {'omniroute/cx-gpt-6.2-sol-medium', 'cx-gpt-6.2-sol-medium', 'gpt-6.2-sol-medium'}
hydrogen = {'agy:gemini-4-hydrogen'}
slots = {'opencode-go/muse-ember-1.1-free', 'meta/muse-ember-1.1', 'opencode-go/subq-savant-1.4-free', 'opencode-go/deepseek-v4.1-flash'}

def route(limited, pair=False):
    plan = plan_spawn(dict(estimate_tokens=1000, required_review_pair=pair), role='review',
                      writer_families=('gpt',), policy=RoutePolicy(),
                      installed=lambda _: True, catalog_rows=(),
                      leg_reader=lambda key, **_: dict(state='limited' if key in limited else 'ok', evidence=None))
    return dict(claude=[l.id for l in plan.legs if l.claude_family],
                seats=[l.id for l in plan.review_seats], error=plan.error)

print(json.dumps({
    'hydrogen': route(hydrogen),
    'both': route(sol | hydrogen),
    'pair': route(sol | hydrogen, True),
    'required_out': route(slots, True)
}))
"#,
    );
    let seats = json!(["opencode-go-muse-ember", "opencode-go-subq-savant"]);
    for stage in ["hydrogen", "both", "pair"] {
        assert_eq!(output[stage]["seats"], seats, "{stage}");
        assert!(output[stage]["error"].is_null(), "{stage}");
    }
    assert_eq!(output["hydrogen"]["claude"], json!([]));
    assert_eq!(
        output["both"]["claude"],
        json!([
            "agy-claude-sonnet-5-5-high",
            "agy-claude-opus-5-5-high",
            "claude-sonnet-5-5-high"
        ])
    );
    assert_eq!(output["pair"]["claude"], output["both"]["claude"]);
    assert_eq!(
        output["required_out"]["seats"],
        json!(["agy-gemini-4-hydrogen-high", "mimo-v2.6-pro"])
    );
    assert!(output["required_out"]["error"].is_null());
}

#[test]
fn probe_inventory_time_counts_against_the_original_deadline() {
    let dir = tempfile::tempdir().unwrap();
    let output = test_python::command()
        .current_dir(dir.path())
        .args([
            "-c",
            r#"
import asyncio, json
from pathlib import Path
from types import SimpleNamespace
from plangraph.routing_support.leg_state import LegStateStore
from plangraph.spawner import leg_probe, probe_cleanup
from plangraph.spawner.host_ready_source import CARGO_BUILD

clock = 100.0
def inventory(_):
    global clock
    clock += 18.0
    return {}

leg_probe._run_logs = inventory
leg_probe.time = probe_cleanup.time = SimpleNamespace(monotonic=lambda: clock, time=lambda: 1000.0)
leg_probe.resolve_harness_client = lambda _: ('/fixture/agy', 'fixture')
leg_probe.caller_heads = lambda: {}
CARGO_BUILD.set({'primary': str(Path.cwd() / 'target')})
dispatched = []
runner = SimpleNamespace()
async def spawn(**kwargs):
    # Mirror the runner's final deadline fence before starting a process.
    probe_cleanup.gate_dispatch(enter=True)
    dispatched.append(kwargs['model_or_combo'])
    return SimpleNamespace(status='completed', exit_code=0, stdout='OK')
runner.spawn = spawn
store = LegStateStore(Path('legs.sqlite'))
leg = SimpleNamespace(harness='agy', model='fixture-model')
result = asyncio.run(leg_probe.probe(runner, leg, timeout_s=17, store=store, role='review'))
print(json.dumps({'result': result, 'state': store.leg_status('agy/fixture-model'), 'dispatched': dispatched}))
"#,
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let view: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(view["result"]["reason"], "probe_pre_dispatch_timeout");
    assert_eq!(view["result"]["seconds"], 18.0);
    assert_eq!(view["result"]["infra"], true);
    assert_eq!(view["state"]["state"], "ok");
    assert_eq!(view["dispatched"], json!([]));
}

#[test]
fn python_cards_and_rust_run_records_hold_the_same_number_of_keys() {
    let python_limit = planner(
        "import json; from plangraph.card_paths import MAX_BATCH_KEYS; print(json.dumps(MAX_BATCH_KEYS))",
    );
    assert_eq!(python_limit, pg_worker_core::run::record::MAX_ITEM_KEYS);
}

#[test]
fn subq_is_last_on_small_cards_and_serves_above_the_ordinary_context_window() {
    let output = planner(
        r#"
import json
from dataclasses import replace
from plangraph.planner.legs import DEFAULT_LEGS
from plangraph.planner.routing import route_card

legs = tuple(replace(l, disabled=None) for l in DEFAULT_LEGS if 'review' in l.roles or l.id == 'deepseek')
print(json.dumps([[l.id for l in route_card(dict(estimate_tokens=size), legs=legs, role='review').legs]
                  for size in (1000, 1100000)]))
"#,
    );
    let small = output[0].as_array().unwrap();
    assert_eq!(
        &small[small.len() - 3..],
        ["claude-haiku-5.5", "deepseek", "opencode-go-subq-savant"].map(Value::from)
    );
    assert_eq!(output[1], json!(["opencode-go-subq-savant"]));
}

/// The installed CLI asks the supervisor for a route without calling spawn.
#[cfg(unix)]
#[test]
fn review_route_cli_previews_through_the_supervisor() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::process::{Command, Stdio};

    let runtime = tempfile::tempdir().unwrap();
    let directory = runtime.path().join("plangraph");
    common::create_private_dir(&directory).unwrap();
    let listener = UnixListener::bind(directory.join("spawnd.sock")).unwrap();
    let args = json!({
        "role":"review", "card":{"title":"Fixture"},
        "writer_families":["claude"],
    });
    let route = json!({"first_leg":{"harness":"muse"}});
    let mut child = Command::new(env!("CARGO_BIN_EXE_pg-spawnd"))
        .arg("review-route")
        .env("XDG_RUNTIME_DIR", runtime.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    write!(child.stdin.take().unwrap(), "{args}").unwrap();

    let peer = std::thread::spawn({
        let route = route.clone();
        move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            let mut input = BufReader::new(stream.try_clone().unwrap());
            let read = |input: &mut BufReader<_>| -> Value {
                let mut line = String::new();
                input.read_line(&mut line).unwrap();
                serde_json::from_str(&line).unwrap()
            };
            assert_eq!(read(&mut input)["method"], "initialize");
            writeln!(stream, "{}", json!({"jsonrpc":"2.0","id":1,"result":{}})).unwrap();
            assert_eq!(read(&mut input)["method"], "notifications/initialized");
            let request = read(&mut input);
            assert_eq!(request["params"]["name"], "plangraph_agent_route");
            assert_eq!(request["params"]["arguments"], args);
            writeln!(
                stream,
                "{}",
                json!({"jsonrpc":"2.0","id":2,"result":{
                    "content":[{"type":"text","text":route.to_string()}]
                }})
            )
            .unwrap();
        }
    });
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    peer.join().unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        route
    );
}

/// Project effort through the shipped CLI using the requested wire mode.
fn project_effort(request: &str, compat: bool) -> Value {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let mut child = Command::new(env!("CARGO_BIN_EXE_pg-spawnd"))
        .arg("review-effort-record")
        .args(compat.then_some("--compat"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(request.as_bytes()).unwrap();
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

/// The compatibility launch records admit only valid elevated decision metadata.
#[test]
fn review_effort_record_cli_preserves_launch_decision() {
    for (effort, decision, expected) in [
        (
            "high",
            "D-6804",
            json!({"effort_decision":"D-6804","review_requested_effort":"high"}),
        ),
        ("medium", "D-6804", json!({})),
        ("high", "unapproved", json!({})),
    ] {
        let request = json!({"effort":effort,"effort_decision":decision}).to_string();
        assert_eq!(project_effort(&request, false), expected);
    }
}

/// Compatibility launches receive a durable diagnostic for rejected metadata.
#[test]
fn review_effort_record_reports_projection_failure() {
    for (request, reason) in [
        (
            r#"{"effort":"high","effort_decision":"unapproved"}"#,
            "invalid_launch_metadata",
        ),
        ("invalid JSON", "invalid_request"),
    ] {
        assert_eq!(
            project_effort(request, true),
            json!({"event":"review_effort_missing","reason":reason})
        );
    }
}

/// Both compatibility spawns use context-pack annotation in their launch worker.
#[test]
fn compatibility_review_effort_uses_the_installed_helper_and_records_optional_failures() {
    let fixture = tempfile::tempdir().unwrap();
    let install = fixture.path().join(".local/bin");
    std::fs::create_dir_all(&install).unwrap();
    let binary = std::path::Path::new(env!("CARGO_BIN_EXE_pg-spawnd"));
    let installed = install.join(binary.file_name().unwrap());
    write_executable(installed, std::fs::read(binary).unwrap());
    let output = test_python::command()
        .args([
            "-c",
            r#"
import json, shutil, subprocess, sys
from pathlib import Path
from unittest.mock import patch
from plangraph.spawner.context_pack import annotate
from plangraph.spawner.item_key import annotate_item

root = Path(sys.argv[1])
card = {'effort': 'high', 'effort_decision': 'D-6804'}

def projected(request):
    record = {'role': 'review', 'status': 'running', 'events': [{'event': 'existing'}]}
    annotate(record, '', request, root)
    assert record['events'][0] == {'event': 'existing'}
    return [
        {k: v for k, v in record.items() if k.startswith(('effort_', 'review_requested_'))},
        [event['reason'] for event in record['events'] if event['event'] == 'review_effort_missing'],
    ]

real_which = shutil.which
def without_spawner(name, *args, **kwargs):
    return None if name == 'pg-spawnd' else real_which(name, *args, **kwargs)

with patch('shutil.which', side_effect=without_spawner), patch('pathlib.Path.home', return_value=root):
    valid = projected(card)
    absent = projected({'effort': 'high'})
    invalid_card = projected({'effort': 'high', 'effort_decision': 'unapproved'})
    with patch('subprocess.check_output', return_value='{"event":"review_effort_missing","reason":"projection_timeout"}'):
        timeout = projected(card)
    invalid = [
        projected({'effort': object(), 'effort_decision': 'D-6804'}),
        projected({'effort': 'high', 'effort_decision': object()}),
    ]
    for reply in (
        'invalid JSON', '123', '"str"', '[]', '{"role":"implement"}',
        '{"effort_decision":"D-6804","review_requested_effort":"high","status":"completed"}',
        OSError(), subprocess.TimeoutExpired('pg-spawnd', 1),
        subprocess.CalledProcessError(2, 'pg-spawnd'),
    ):
        with patch('subprocess.check_output', **({'side_effect': reply} if isinstance(reply, Exception)
                                                 else {'return_value': reply})):
            invalid.append(projected(card))
    with patch('plangraph.fleet_snapshot._projection_binary', side_effect=RuntimeError('no helper')):
        invalid.append(projected(card))
    identity = {'role': 'review', 'status': 'running'}
    with patch('plangraph.fleet_snapshot._projection_binary', side_effect=AssertionError('identity starts a process')), \
         patch('shutil.which', side_effect=AssertionError('identity searches PATH')):
        annotate_item(identity, card)
print(json.dumps(dict(valid=valid, absent=absent, invalid_card=invalid_card, timeout=timeout,
                      invalid=invalid, identity=identity)))
"#,
        ])
        .arg(fixture.path())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let output: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        output["valid"],
        json!([{"effort_decision":"D-6804","review_requested_effort":"high"}, []])
    );
    assert_eq!(output["absent"], json!([{}, []]));
    assert_eq!(
        output["invalid_card"],
        json!([{}, ["invalid_launch_metadata"]])
    );
    assert_eq!(output["timeout"], json!([{}, ["projection_timeout"]]));
    assert_eq!(
        output["invalid"],
        json!(vec![json!([{}, ["helper_call_failed"]]); 12])
    );
    assert!(output["identity"].get("effort_decision").is_none());
    assert_eq!(output["identity"]["status"], "running");
}
