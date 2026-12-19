#[cfg(test)]
#[path = "../../test_support/python.rs"]
mod test_python;

use std::path::Path;

/// Measure current review legs through the CLI and isolate its ambient tier input.
#[test]
fn review_route_preserves_benchmark_evidence_and_operator_order() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let state = tempfile::tempdir().unwrap();
    let output = test_python::command()
        .current_dir(&repo)
        // Admission and ordering are independent of the clients on the test runner.
        .env("PLANGRAPH_OWN_HARNESS", "off")
        .env("PLANGRAPH_OMNIROUTE_LEG_STATE", "0")
        .env("PLANGRAPH_CATALOG_DB", state.path().join("unseeded.sqlite"))
        .env("XDG_STATE_HOME", state.path())
        .env_remove("PLANGRAPH_REQUIRE_BENCH")
        .env_remove("PLANGRAPH_ROUTE_POLICY")
        .env_remove("META_API_KEY")
        .args([
            "-c",
            r#"
from contextlib import redirect_stdout, redirect_stderr
from io import StringIO
import json
from pathlib import Path
import sys
from unittest.mock import patch
from plangraph.planner.routing import plan_spawn
from plangraph.routing_support import catalog_db, resolver
from plangraph.spawner.bench_entry import benchmark_options
from plangraph.spawner.cli import main

state = Path(sys.argv[1])
db = str(state / 'catalog.sqlite')
with redirect_stdout(StringIO()):
    seeded = catalog_db.main(['--db-path', db, 'init-and-seed'])
rows = benchmark_options(False, db)['benchmark']
card = {'estimate_tokens': 1000}
def route(*extra):
    buffer, diagnostics = StringIO(), StringIO()
    with redirect_stdout(buffer), redirect_stderr(diagnostics):
        rc = main(['--state', str(state), 'route', '--role', 'review', '--writer-family',
                   'claude', '--json', '--card', json.dumps(card), *extra])
    return {'rc': rc, 'plan': json.loads(buffer.getvalue()),
            'stderr': diagnostics.getvalue() if rc else ''}

with patch.dict(plan_spawn.__kwdefaults__, {'catalog_rows': ()}):
    measured = route('--bench-db', db)
    bare = route()
catalog = [{'id': 'agy/gemini-4-hydrogen-high', 'tier': 'paid', 'available': 1, 'active': True}]
with patch.object(resolver, 'get_catalog_models', return_value=catalog) as read:
    ambient = route()
    with patch.dict(plan_spawn.__kwdefaults__, {'catalog_rows': ()}):
        pinned = route()
    reads = read.call_count

print(json.dumps({'seeded': seeded, 'rows': list(rows), 'measured': measured, 'bare': bare,
                  'ambient': ambient, 'pinned': pinned, 'reads': reads}))
"#,
        ])
        .arg(state.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["seeded"], 0);
    for id in [
        "qoder/qwen3.8-flash-next",
        "agy/gemini-3.8-flash-tiered-high",
        "agy/claude-sonnet-5-5-medium",
        "mimo/mimo-v2.6-pro",
        "mimo/mimo-v2.6-flash",
    ] {
        assert!(
            result["rows"]
                .as_array()
                .unwrap()
                .contains(&serde_json::Value::from(id)),
            "{id}"
        );
    }
    for stage in ["measured", "bare", "ambient", "pinned"] {
        assert_eq!(result[stage]["rc"], 0, "{}", result[stage]);
        assert_eq!(result[stage]["plan"]["p_source"], "operator-order");
    }
    let candidate = |plan: &serde_json::Value, id: &str| {
        plan["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .find(|leg| leg["leg"] == id)
            .cloned()
            .unwrap()
    };
    let sonnet = "agy-claude-sonnet-5-5-high";
    for id in [sonnet, "mimo-v2.6-flash"] {
        let leg = candidate(&result["measured"]["plan"], id);
        assert_eq!(leg["p_source"], "measured", "{id}");
        assert!(leg["u_core"].is_number(), "{id}");
    }
    let bare = &result["bare"]["plan"];
    assert!(bare["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .all(|leg| { leg["u_core"].is_null() && leg["p_source"] == "prior" }));
    assert_eq!(
        bare["legs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|leg| leg["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "agy-gemini-4-hydrogen-high",
            "opencode-go-muse-ember",
            "agy-gemini-4-argon-medium",
            "agy-gemini-4-argon-low",
            "opencode-go-subq-savant",
            "opencode-go-deepseek-v4-flash",
            "gpt-6.2-sol-medium",
            "mimo-v2.6-pro",
            "opencode-deepseek-v4.1-flash-free",
            "agy-gpt-oss-120b",
        ]
    );
    let ambient = &result["ambient"]["plan"];
    let hydrogen = "agy-gemini-4-hydrogen-high";
    assert_eq!(result["reads"], 1);
    assert_eq!(candidate(ambient, hydrogen)["tier"], "paid");
    assert_eq!(ambient["first_leg"]["id"], hydrogen);
    assert_eq!(result["pinned"]["plan"]["legs"], bare["legs"]);
}

#[test]
fn benchmark_rows_keep_effort_harness_provenance_and_missing_values() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let state = tempfile::tempdir().unwrap();
    let output = test_python::command()
        .current_dir(&repo)
        .env("PYTHONPATH", repo.join("src"))
        .env("PLANGRAPH_CATALOG_DB", state.path().join("catalog.sqlite"))
        .env(
            "PLANGRAPH_BENCH_PENDING",
            repo.join("configuration/benchmark_data_pending.json"),
        )
        .args([
            "-c",
            r#"
import asyncio
from dataclasses import replace
import json
import os
from pathlib import Path
import sqlite3
from types import SimpleNamespace
from unittest.mock import patch

from plangraph.planner.benchmarks import BenchRequired, benchmark_for_leg, benchmark_rows_from_db
from plangraph.planner.legs import DEFAULT_LEGS, leg_active, spawnable_legs
from plangraph.planner.routing import plan_spawn
from plangraph.routing_support.catalog_db import CatalogDB
from plangraph.spawner.bench_entry import benchmark_options
from plangraph.spawner.mcp import MCPSpawnerServer

catalog_path = Path(os.environ['PLANGRAPH_CATALOG_DB'])
with CatalogDB(catalog_path) as db:
    db.init_and_seed()
    model = 'mimo/mimo-v2.6-pro'
    def record(effort, harness, origin, score, cost=None, at='2000-01-01', model_id=model):
        db.conn.execute('''INSERT INTO catalog_benchmark_measurements
            (model_id, effort, harness, origin, score, cost_per_task_usd, measured_at, source_url)
            VALUES (?, ?, ?, ?, ?, ?, ?, ?)''',
            (model_id, effort, harness, origin, score, cost, at, 'https://example.invalid/bench'))
    for family in ('gpt-6.2-sol', 'gpt-6-luna', 'mimo-v2.6'):
        model_id = 'fixture/' + family
        query = 'SELECT imputed FROM catalog_benchmark_rows WHERE model_id=?'
        record('medium', 'fixture', 'aa-index', 75, model_id=model_id)
        assert db.conn.execute(query, (model_id,)).fetchone()[0] == 1, family
        record('medium', 'fixture', 'own', 50, model_id=model_id)
        assert db.conn.execute(query, (model_id,)).fetchone()[0] == 0, family
    recent, stale = db.conn.execute("SELECT datetime('now', '-44 days'), datetime('now', '-46 days')").fetchone()
    record('high', 'mimo', 'aa-index', 90)
    record('high', 'mimo', 'deepswe', 80)
    record('high', 'mimo', 'own', 0.0, 0.0, at=stale)
    record('low', 'mimo', 'cursorbench', 13)
    record('low', 'mimo', 'frontierswe', 66)
    record('low', 'mimo', 'aa-index', 90)
    record('low', 'opencode', 'deepswe', 20, at=recent)
    record('low', 'opencode', 'cursorbench', 100, at=recent)
    record('max', 'fixture', 'aa-index', 90)
    record('max', 'fixture', 'frontierswe', 60)
    for origin in ('aider', 'livebench', 'swe-bench-verified'):
        try:
            record('high', 'mimo', origin, 100)
        except sqlite3.IntegrityError:
            pass
        else:
            raise AssertionError(origin)
    db.conn.commit()
    rows = {(row['effort'], row['harness']): row for row in db.get_model(model)['benchmark_rows']}
    own = rows['high', 'mimo']
    assert {'model_id', 'effort', 'harness', 'score', 'score_se', 'n_runs', 'steps',
            'cost_per_task_usd', 'tokens_per_task', 'imputed', 'effort_channel',
            'index_version', 'source_url', 'measured_at', 'origin'} <= own.keys()
    assert own['origin'] == 'own' and not own['imputed']
    assert own['score'] == own['cost_per_task_usd'] == 0.0 and own['stale']
    assert own['n_runs'] is None and own['tokens_per_task'] is None and own['score_se'] is None
    assert rows['low', 'mimo']['imputed'] and rows['low', 'mimo']['cost_per_task_usd'] is None
    assert rows['low', 'mimo']['origin'] == 'cursorbench'
    assert rows['low', 'opencode']['score'] == 20 and not rows['low', 'opencode']['stale']
    assert rows['max', 'fixture']['origin'] == 'frontierswe'
    data = benchmark_options()['benchmark']
    assert {(r['effort'], r['harness']): r for r in data[model]['benchmark_rows']} == rows
    for leg in spawnable_legs():
        key = leg.model if '/' in leg.model else f'{leg.harness}/{leg.model}'
        cells = data.get(key, {}).get('benchmark_rows', ())
        if leg_active(leg, now=float('inf')) and any(
                cell['score'] is not None and cell['harness'] in ('', leg.harness)
                and (cell['effort'] == (leg.effort or '') or (cell['legacy'] and leg.effort is None))
                for cell in cells):
            assert benchmark_for_leg(data, leg) is not None, leg.id
    muse = next(leg for leg in DEFAULT_LEGS if leg.id == 'opencode-go-muse-spark')
    assert benchmark_for_leg(data, muse)['effort'] == 'xhigh'
    assert benchmark_for_leg(data, replace(muse, effort='low')) is None
    base = next(leg for leg in DEFAULT_LEGS if leg.id == 'mimo-v2.6-pro')
    missing = replace(base, effort='high')
    assert benchmark_for_leg(data, missing) is None
    leg = replace(base, effort='low')
    def leg_status(*args, **kwargs):
        return {'state': 'ok', 'evidence': None}
    plan = plan_spawn({'estimate_tokens': 1000}, role='review', writer_families=('gpt',),
                      legs=(leg,), benchmark=data, strict=True, leg_reader=leg_status,
                      catalog_rows=db.list_models())
    assert not plan.gaps and plan.candidates[0]['u_core'] is not None
    try:
        plan_spawn({'estimate_tokens': 1000}, role='review', writer_families=('gpt',),
                   legs=(missing,), benchmark=data, strict=True, leg_reader=leg_status,
                   catalog_rows=db.list_models())
    except BenchRequired as error:
        assert error.gaps == [{'leg': missing.id, 'model': missing.model, 'reason': 'no benchmark row'}]
    else:
        raise AssertionError('strict route accepted a missing effort cell')

    # Call the public catalog query with a deterministic live-state reader.
    server = SimpleNamespace(_source_guard=SimpleNamespace(check=lambda *a: None))
    with patch('plangraph.spawner.mcp.get_catalog_models', db.list_models), \
            patch('plangraph.spawner.mcp.leg_status', leg_status):
        queried = asyncio.run(MCPSpawnerServer.call_tool(server, 'plangraph_agent_query_catalog', {}))
    queried_models = {row['id']: row for row in queried['models']}
    assert queried_models[model]['benchmark_rows'] == list(rows.values())
    muse_row, = queried_models[muse.model]['benchmark_rows']
    if not (muse_row['source_url'] and muse_row['source_date']):
        pending = json.loads(Path(os.environ['PLANGRAPH_BENCH_PENDING']).read_text(encoding='utf-8'))
        entry = next(row for row in pending if row['subject'] == muse.model and row['effort'] == muse_row['effort'])
        assert {'source_url', 'source_date', 'source_identity'} <= set(entry['problems'])
        assert 'publisher record' in entry['reason']
    db.init_and_seed()
    assert any(row['origin'] == 'own' for row in db.get_model(model)['benchmark_rows'])
    export = db.export_json()
restored_path = catalog_path.with_name('restored.sqlite')
assert not restored_path.exists()
with CatalogDB(restored_path) as restored:
    restored.init_and_seed()
    assert not any(row['origin'] == 'own' for row in restored.get_model(model)['benchmark_rows'])
    restored.import_json(export)
    assert [row for row in restored.get_model(model)['benchmark_rows'] if row['origin'] == 'own'] == [own]
legacy_path = catalog_path.with_name('legacy.sqlite')
legacy_model = 'fixture/legacy-only'
with CatalogDB(legacy_path) as legacy:
    legacy.conn.executescript(Path('src/plangraph/spawner/catalog_schema.sql').read_text(encoding='utf-8'))
    with legacy.conn:
        legacy.conn.execute("""INSERT INTO catalog_providers
            (provider_id, tier, transport, updated_at) VALUES ('fixture', 'free', 'cli', '2000-01-01')""")
        legacy.conn.execute("""INSERT INTO catalog_models
            (model_id, provider_id, upstream_id, family, context_tokens, max_output_tokens, status)
            VALUES (?, 'fixture', 'legacy-only', 'fixture', 1000, 100, 'active')""", (legacy_model,))
        legacy.conn.execute("""INSERT INTO catalog_benchmarks
            (model_id, aa_intelligence, verified_tok_per_s, cost_per_task_usd, updated_at)
            VALUES (?, 42.5, 13.0, 0.0, '2000-01-01')""", (legacy_model,))
    assert legacy.conn.execute("SELECT 1 FROM sqlite_master WHERE name='catalog_benchmark_rows'").fetchone() is None
before = legacy_path.read_bytes()
legacy_rows, errors = benchmark_rows_from_db(legacy_path)
assert not errors, errors
assert set(legacy_rows) == {legacy_model}
legacy_row = legacy_rows[legacy_model]
assert legacy_row['aa_intelligence'] == 42.5 and legacy_row['verified_tok_per_s'] == 13.0
assert legacy_row['cost_per_task_usd'] == 0.0 and legacy_row['benchmark_row_count'] == 1
assert legacy_path.read_bytes() == before
"#,
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Load the Rust-projected seat as a configured planner candidate.
fn kimi_catalog_leg() -> serde_json::Value {
    let catalog = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../catalog/ai-registry.json");
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_pg-spawnd"))
        .args(["render-review-order", "--catalog"])
        .arg(catalog)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let registry: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let id = "opencode-go-kimi-k3.1-pro";
    let seat = &registry["policy"]["spawner_seats"][id];
    let (provider, model) = seat["model"].as_str().unwrap().split_once('/').unwrap();
    let model = &registry["models"][model];
    let provider = &registry["providers"][provider.replace('-', "_")];
    serde_json::json!({
        "id":id, "tier":provider["tier"], "harness":seat["harness"], "model":seat["model"],
        "family":model["family"], "roles":seat["roles"], "web_access":seat["web_access"],
        "windows":["128k"], "max_request_tokens":model["context_usable"]["tokens"],
        "trains_on_data":provider["trains_on_prompts"],
    })
}

/// OpenCode Go supplies Kimi's subscription tier to the live review route.
#[test]
fn kimi_k31_pro_is_a_web_capable_moonshot_review_leg() {
    let output = test_python::command()
        .env_remove("PLANGRAPH_ROUTE_POLICY")
        .args([
            "-c",
            r#"
import json, sys
from plangraph.planner.legs import Leg
from plangraph.planner.routing import plan_spawn

kimi = Leg(**json.loads(sys.argv[1]))
catalog = (dict(id=kimi.model, available=1, active=True),)
plan = plan_spawn({'estimate_tokens': 1000}, role='review',
                  writer_families=('gpt',), catalog_rows=catalog, legs=(kimi,),
                  installed=lambda _: True,
                  leg_reader=lambda *args, **kwargs: {'state': 'available', 'evidence': None})
print(json.dumps(plan.to_dict()['legs']))
"#,
        ])
        .arg(kimi_catalog_leg().to_string())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let legs: Vec<serde_json::Value> = serde_json::from_slice(&output.stdout).unwrap();
    let kimi = legs
        .iter()
        .find(|leg| leg["id"] == "opencode-go-kimi-k3.1-pro")
        .expect("the review route should offer Kimi K3.1 Pro");
    assert_eq!(kimi["model"], "opencode-go/kimi-k3.1-pro");
    assert_eq!(kimi["family"], "moonshot");
    assert_eq!(kimi["tier"], "subscription");
    assert_eq!(kimi["web_access"], true);
}

#[test]
fn kimi_k31_pro_implementation_admission_follows_go_quota() {
    let output = test_python::command()
        .env_remove("PLANGRAPH_ROUTE_POLICY")
        .args([
            "-c",
            r#"
import json, sys
from plangraph.planner.legs import Leg
from plangraph.planner.routing import plan_spawn

model = 'opencode-go/kimi-k3.1-pro'
legs = (Leg(**json.loads(sys.argv[1])),)
catalog = (dict(id=legs[0].model, available=1, active=True),)
def route(down):
    return plan_spawn({'estimate_tokens': 1000}, role='implement', catalog_rows=catalog, legs=legs,
                      installed=lambda _: True,
                      leg_reader=lambda key, **scope: {
                          'state': 'limited' if down and key == model else 'available',
                          'evidence': None,
                      }).to_dict()

print(json.dumps({'available': route(False), 'limited': route(True)}))
"#,
        ])
        .arg(kimi_catalog_leg().to_string())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let includes_kimi = |stage: &str| {
        result[stage]["legs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|leg| leg["id"] == "opencode-go-kimi-k3.1-pro")
    };
    assert!(includes_kimi("available"), "available Go leg is eligible");
    assert!(!includes_kimi("limited"), "limited Go leg is skipped");
}
