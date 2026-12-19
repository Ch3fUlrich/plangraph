//! Native review projection and its Python compatibility boundary.
#[path = "../../test_support/python.rs"]
mod test_python;

use serde_json::Value;
use std::process::Command;

/// An explicit native seat ID keeps its rank and appears once even on collision.
#[test]
fn explicit_codex_probe_keeps_ids_and_ranks_in_sync() {
    let root = tempfile::tempdir().unwrap();
    let missing = root.path().join("projection.json");
    for codex in ["codex", "fixture-codex", "mimo-v2.6-pro"] {
        let result = Command::new(env!("CARGO_BIN_EXE_pg-spawnd"))
            .args(["render-review-order", "--probe", codex])
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
        let order: Value = serde_json::from_slice(&result.stdout).unwrap();
        let ids = order["ids"].as_array().unwrap();
        let ranks = order["ranks"].as_object().unwrap();
        assert_eq!(ids.len(), ranks.len());
        for (position, id) in ids.iter().enumerate() {
            let id = id.as_str().unwrap();
            assert!(!ids[..position].iter().any(|earlier| earlier == id));
            assert!(ranks[id].is_u64(), "missing rank for {id}");
        }
        assert_eq!(ranks[codex], 5);
        assert_eq!(ranks.contains_key("codex"), codex == "codex");
        let result = Command::new(env!("CARGO_BIN_EXE_pg-spawnd"))
            .args(["render-review-order", "--load"])
            .arg(&missing)
            .arg(codex)
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
        let projection: Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(projection["probe"], order);
    }
}

/// A missing or corrupt on-disk projection falls back to the packaged catalog.
#[test]
fn review_projection_transport_failure_keeps_packaged_data() {
    let root = tempfile::tempdir().unwrap();
    let checkout = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let catalog = checkout.join("catalog/ai-registry.json");
    let load = |file: &std::path::Path| projection(&["--load"], file, &["gpt-6.2-sol-medium"]);
    let packaged = load(&checkout.join("src/plangraph/config/spawner-review-order.json"));
    assert_eq!(packaged["native"]["ids"][0], "agy-gemini-4-hydrogen-high");
    let catalog = projection(&["--catalog"], &catalog, &[]);
    assert!(catalog["models"]
        .as_object()
        .is_some_and(|models| !models.is_empty()));
    assert!(
        catalog["policy"]["spawner_seats"]["opencode-go-kimi-k3.1-pro"]["roles"]
            .as_array()
            .unwrap()
            .iter()
            .any(|role| role == "review")
    );
    let path = root.path().join("projection.json");
    assert_eq!(load(&path), packaged);
    std::fs::write(&path, "invalid JSON").unwrap();
    assert_eq!(load(&path), packaged);
}

fn projection(before: &[&str], file: &std::path::Path, after: &[&str]) -> Value {
    let result = Command::new(env!("CARGO_BIN_EXE_pg-spawnd"))
        .arg("render-review-order")
        .args(before)
        .arg(file)
        .args(after)
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    serde_json::from_slice(&result.stdout).unwrap()
}

/// Run the Python planner against a fixed credential policy and disposable state.
fn planner_fixture(script: &str) -> Value {
    let root = tempfile::tempdir().unwrap();
    let mut command = test_python::command();
    assert!(test_python::use_cargo_binary(&mut command, "plangraph"));
    command
        .env("XDG_CONFIG_HOME", root.path())
        .env("XDG_STATE_HOME", root.path())
        .env("PLANGRAPH_CATALOG_DB", root.path().join("catalog.sqlite"))
        .env_remove("PLANGRAPH_ROUTE_POLICY")
        .args(["-c", &format!("{PLANNER_FIXTURE}\n{script}")])
        .arg(root.path());
    let output =
        pg_worker_core::host_command::capture(&mut command, std::time::Duration::from_secs(60))
            .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("planner fixture returned JSON")
}

const PLANNER_FIXTURE: &str = r#"
import json
import sys
from pathlib import Path
from unittest.mock import patch
from plangraph.planner import legs, routing
from plangraph.routing_support import liveness, resolver

root = Path(sys.argv[1])
unconfigured = {legs.REVIEW_NEON, 'opencode-meta-muse-ember'}
def credentials(leg):
    return 'missing_key: fixture' if leg.id in unconfigured else None
patch.object(liveness, 'credential_skip_reason', side_effect=credentials).start()
patch.object(routing, 'credential_skip_reason', side_effect=credentials).start()
patch.object(resolver, 'get_catalog_models', return_value=[]).start()
card = dict(estimate_tokens=1000, diff_ref=dict(repo=str(root), base='a', head='b'))
def route(family, reader):
    return routing.plan_spawn(card, role='review', writer_families=(family,),
                              leg_reader=reader, catalog_rows=())
def ids(plan):
    return [leg.id for leg in plan.legs]
"#;

const PLANNER_LEAD: &[&str] = &[
    "opencode-go-muse-ember",
    "opencode-go-subq-savant",
    "opencode-go-deepseek-v4-flash",
    "agy-gemini-4-hydrogen-high",
];

/// Compare Python probes with the legacy route and native probes with the catalog ranks.
#[test]
fn test_review_probe_coverage_equals_review_route() {
    let result = planner_fixture(
        r#"
from plangraph.routing_support.leg_state import LegStateStore
plan = route('openai', LegStateStore(root / 'legs.sqlite'))
rows = legs.routed_review_legs()
print(json.dumps({
    'route': ids(plan),
    'eligible_probes': [leg.id for leg in rows if leg.family not in {'gpt', 'claude'}],
    'all_probes': [leg.id for leg in rows],
    'probe_policy': [leg for leg in legs.REVIEW_ORDER
                     if leg not in unconfigured],
}))
"#,
    );
    assert_eq!(result["route"], result["eligible_probes"]);
    assert_eq!(result["all_probes"], result["probe_policy"]);
    let route = result["route"].as_array().unwrap();
    assert_eq!(
        &route[..PLANNER_LEAD.len()],
        serde_json::json!(PLANNER_LEAD).as_array().unwrap()
    );
    let output = Command::new(env!("CARGO_BIN_EXE_pg-spawnd"))
        .args(["render-review-order", "--probe", "gpt-6.2-sol-medium"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let native: Value = serde_json::from_slice(&output.stdout).unwrap();
    let ids = native["ids"].as_array().unwrap();
    let ranks = native["ranks"].as_object().unwrap();
    assert_eq!(ids.len(), ranks.len());
    assert!(ids
        .iter()
        .all(|id| ranks.contains_key(id.as_str().unwrap())));
    assert_eq!(
        &ids[..5],
        serde_json::json!([
            "agy-gemini-4-hydrogen-high",
            "opencode-go-muse-ember",
            "opencode-meta-muse-ember",
            "opencode-go-subq-savant",
            "opencode-go-deepseek-v4-flash",
        ])
        .as_array()
        .unwrap()
    );
    let kimi = ids
        .iter()
        .position(|id| id == "opencode-go-kimi-k3.1-pro")
        .unwrap();
    let argon = ids
        .iter()
        .position(|id| id == "agy-gemini-4-argon-low")
        .unwrap();
    assert!(kimi < argon);
}

/// Pin the D-7192 order used by the Python planner, including its family exclusions.
#[test]
fn test_review_order_rule_350_mimo_pro_then_flash_then_326() {
    let result = planner_fixture(
        r#"
card['estimate_tokens'] = 20000
available = lambda *args, **kwargs: {'state': 'available', 'evidence': None}
openai = route('openai', available)
gemini = route('gemini', available)
argon = next(leg for leg in openai.legs if leg.id == 'agy-gemini-4-argon-low')
print(json.dumps({'required': legs.REVIEW_ORDER, 'openai': ids(openai),
                  'gemini': ids(gemini), 'argon': [argon.model, argon.family, argon.effort]}))
"#,
    );
    assert_eq!(
        result["required"],
        serde_json::json!([
            "opencode-go-muse-ember",
            "opencode-meta-muse-ember",
            "opencode-go-subq-savant",
            "opencode-go-deepseek-v4-flash",
            "agy-gemini-4-hydrogen-high",
            "gpt-6.2-sol-medium",
            "mimo-v2.6-pro",
            "opencode-deepseek-v4.1-flash-free",
            "agy-gemini-4-neon-medium",
            "agy-claude-sonnet-5-5-high",
            "agy-claude-opus-5-5-high",
            "claude-sonnet-5-5-high",
            "mimo-v2.6-flash",
            "agy-gemini-4-argon-low",
            "agy-gemini-4-argon-medium"
        ])
    );
    assert_eq!(
        result["openai"],
        serde_json::json!([
            "opencode-go-muse-ember",
            "opencode-go-subq-savant",
            "opencode-go-deepseek-v4-flash",
            "agy-gemini-4-hydrogen-high",
            "mimo-v2.6-pro",
            "opencode-deepseek-v4.1-flash-free",
            "mimo-v2.6-flash",
            "agy-gemini-4-argon-low",
            "agy-gemini-4-argon-medium"
        ])
    );
    assert_eq!(
        result["gemini"],
        serde_json::json!([
            "opencode-go-muse-ember",
            "opencode-go-subq-savant",
            "opencode-go-deepseek-v4-flash",
            "gpt-6.2-sol-medium",
            "mimo-v2.6-pro",
            "opencode-deepseek-v4.1-flash-free",
            "mimo-v2.6-flash",
            "cx-gpt-6-luna",
            "agy-gpt-oss-120b",
        ])
    );
    assert_eq!(
        result["argon"],
        serde_json::json!(["gemini-4-argon-low", "gemini", "low"])
    );
}

/// A scheduled failed probe removes both Argon efforts until a recovery sweep.
#[test]
fn test_review_probe_selects_routed_legs_and_excludes_failed_from_route() {
    let result = planner_fixture(
        r#"
import asyncio
import shutil
from types import SimpleNamespace
from plangraph.routing_support import leg_state
from plangraph.spawner import host_ready_source, leg_probe
from plangraph.spawner.service import SpawnService

store = leg_state.LegStateStore(root / 'probes.sqlite')
argon = ('gemini-4-argon-low', 'gemini-4-argon-medium')
failing = set(argon)
seen = []
class Runner:
    state = root
    leg_reader = store
    _tasks = {}
    jobs = {}
    async def spawn(self, **kwargs):
        model = kwargs['model_or_combo']
        seen.append((kwargs['role'], kwargs['prompt']))
        fail = model in failing
        return SimpleNamespace(job_id=f'j-{len(seen)}', status='failed' if fail else 'completed',
                               exit_code=1 if fail else 0, stdout='' if fail else 'OK',
                               stderr='simulated review failure' if fail else '',
                               events=[{'event': 'opencode_reasoning_exhausted'}] if fail else [])
    async def cancel(self, job_id):
        pass

runner = Runner()
async def inline_io(function, *args, **kwargs):
    return function(*args, **kwargs)
patch.object(asyncio, 'to_thread', new=inline_io).start()
patch.object(host_ready_source, 'build_target', return_value={'schema': 1, 'mount': None,
             'primary': str(root / 'cargo')}).start()
patch.object(leg_probe, 'caller_heads', return_value={'cwd': 'fixture-head'}).start()
patch.object(shutil, 'which', side_effect=lambda name, **kwargs:
             None if name == 'pg-spawnd' else '/bin/' + name).start()
patch.object(leg_probe, 'resolve_harness_client', return_value=('/fixture/client', ())).start()
patch.object(leg_probe, '_check_manage_key', return_value=None).start()
patch('plangraph.planner.seats.head_writer_families', return_value=[]).start()
def sweep():
    return asyncio.run(leg_probe.probe_many(runner, all_reviewers=True, timeout=5))
first = sweep()
argon_key = 'agy/gemini-4-argon-low'
down = store.leg_status(argon_key)
plan = route('openai', store)
provider = SimpleNamespace(snapshot=lambda: {
    name: SimpleNamespace(available=True, stale=False)
    for name in ('opencode', 'mimo', 'omniroute', 'console-deepseek', 'opencode-go')})
adapter = leg_state.LegAdapter(store, provider,
                              lambda: tuple(leg.model for leg in legs.routed_review_legs()),
                              enabled=True, clock=lambda: 0)
svc = SpawnService(runner=runner, state=root, leg_reader=adapter)
before = svc.route(card, role='review', writer_families=('openai',), benchmark={})

failing.clear()
with patch.object(leg_probe.time, 'time', return_value=down['evidence']['reset_at']):
    recovered = sweep()
    after = svc.route(card, role='review', writer_families=('openai',), benchmark={})
    status_after = store.leg_status(argon_key)['state']
print(json.dumps({
    'first_ok': first['ok'], 'probed': [row['id'] for row in first['probes']],
    'eligible': [leg.id for leg in legs.routed_review_legs()],
    'all_review_prompts': bool(seen) and all(
        (role, prompt) == ('review', leg_probe.REVIEW_PROMPT) for role, prompt in seen),
    'status_before': down['state'], 'plan': ids(plan), 'before': ids(before),
    'skip_reported': any(s['leg'] == 'agy-gemini-4-argon-low' and s['reason'] == 'down'
                        for s in plan.skipped),
    'recovered': recovered['ok'], 'status_after': status_after,
    'after': ids(after),
}))
"#,
    );
    assert_eq!(result["first_ok"], false);
    assert_eq!(result["probed"], result["eligible"]);
    assert_eq!(result["all_review_prompts"], true);
    assert_eq!(result["status_before"], "down");
    assert_eq!(result["skip_reported"], true);
    for key in ["plan", "before", "after"] {
        let ids = result[key].as_array().unwrap();
        assert_eq!(
            &ids[..PLANNER_LEAD.len()],
            serde_json::json!(PLANNER_LEAD).as_array().unwrap()
        );
        for argon in ["agy-gemini-4-argon-low", "agy-gemini-4-argon-medium"] {
            assert_eq!(
                ids.iter().any(|id| id == argon),
                key == "after",
                "{key}: {ids:?}"
            );
        }
    }
    assert_eq!(result["recovered"], true);
    assert_eq!(result["status_after"], "ok");
}
