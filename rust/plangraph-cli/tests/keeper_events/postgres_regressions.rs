//! PostgreSQL replacements for the cache, anchor, and oversight regressions.
use super::keeper_postgres;
use serde_json::{json, Value};
use std::path::Path;

fn observe(script: &str) -> Option<Value> {
    let dir = tempfile::tempdir().unwrap();
    let output = keeper_postgres::command()?
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .env("PLANGRAPH_BIN", env!("CARGO_BIN_EXE_plangraph"))
        .env("PLANGRAPH_KEEPER_PARSER", env!("CARGO_BIN_EXE_plangraph"))
        .arg(
            r#"
import json, os, sys
from pathlib import Path
import psycopg
from psycopg import sql
sys.path.insert(0, str(Path.cwd() / 'tests'))
from keeper_util import World, seed, to_claimed
root = Path(sys.argv[1])
dsn = os.environ['PG_DSN']
w = World(root)
schema = sql.Identifier(w.conn.schema)
try:
    exec(sys.argv[2])
finally:
    w.close()
    with psycopg.connect(dsn, autocommit=True) as db:
        db.execute(sql.SQL('DROP SCHEMA {} CASCADE').format(schema))
"#,
        )
        .arg(dir.path())
        .arg(script)
        .arg(env!("CARGO_BIN_EXE_plangraph"))
        .output()
        .unwrap();
    if output.status.code() == Some(77) {
        eprintln!("{}", String::from_utf8_lossy(&output.stderr));
        return None;
    }
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Some(serde_json::from_slice(&output.stdout).unwrap())
}

#[test]
fn test_brief_stats_reports_median_and_p90() {
    let Some(result) = observe(
        r#"
import subprocess
from door_util import Doors
seed(w, [('A', []), ('B', [])])
doors = Doors(w, root)
token = root / 'router.token'
token.write_text(w.tok('router'))
token.chmod(0o600)
try:
    briefs = [doors.http('router', 'GET', '/v1/show?key=demo:' + key + '&brief=1&fmt=text')[1]
              for key in ['A', 'B', 'GOAL']]
    result = subprocess.run([sys.argv[3], 'keeper', 'brief-stats'], capture_output=True, text=True,
                            env=dict(os.environ, PG_URL=doors.url, PG_TOKEN_FILE=str(token),
                                     PLANGRAPH_ENV_FILE=str(root / 'empty.env')))
    print(json.dumps([result.returncode, result.stdout, sorted(map(len, briefs))]))
finally:
    doors.close()
"#,
    ) else {
        return;
    };
    assert_eq!(result[0], 0);
    let median = result[2][1].as_u64().unwrap();
    let p90 = result[2][2].as_u64().unwrap();
    assert_eq!(result[1], format!("open items: 3\nmedian brief: {median} chars (~{} tokens)\np90 brief: {p90} chars (~{} tokens)\n", median/4, p90/4));
}

#[test]
fn test_miscased_closes_with_valid_token_closes_only_that_key() {
    let Some(result) = observe(
        r#"
from plangraph.keeper.errors import Refused
from test_keeper_close import KEY, _world
from test_keeper_followups import _row
outcomes = []
for name, clause in [('matching','closes: demo:A'), ('different','CLOSES: demo:Z')]:
    path = root / name
    path.mkdir()
    item = _world(path, _row(clause))
    ident = sql.Identifier(item.conn.schema)
    try:
        try:
            outcomes.append(item.store.close_on_decision(item.p('router'), KEY, item.batch_ref)['state'])
        except Refused as exc:
            outcomes.append(exc.code)
    finally:
        item.close()
        with psycopg.connect(dsn, autocommit=True) as db:
            db.execute(sql.SQL('DROP SCHEMA {} CASCADE').format(ident))
print(json.dumps(outcomes))
"#,
    ) else {
        return;
    };
    assert_eq!(result, json!(["done", "evidence_unverified"]));
}

#[test]
fn postgres_integrity_detects_tampered_item_projections() {
    let Some(result) = observe(
        r#"
from plangraph.keeper import auth, events
from test_keeper_record_run import started
seed(w, [(name, []) for name in 'ABCDEF'])
to_claimed(w, 'demo:A', lease_s=4 * 3600)
to_claimed(w, 'demo:B')
auth.add_principal(w.conn, 'fixture-spawner', 'spawner', [])
w.store.record_run(auth.Principal('fixture-spawner', 'spawner', []),
                   'demo:B', started(writer={'model': 'm1'}))
for key, kind in [('C', 'question'), ('D', 'operator_task'), ('E', 'operator_task')]:
    w.store.set_kind(w.p('router'), 'demo:' + key, kind)
clean = w.store.verify_integrity()
untouched = events.fold(events.read_events(w.conn))['demo:F']
with psycopg.connect(dsn, autocommit=True) as db:
    db.execute(sql.SQL('SET search_path TO {}').format(schema))
    for statement in [
        "UPDATE items SET lease_until='2000-01-01T00:00:00Z' WHERE key='demo:A'",
        "UPDATE items SET writer_model='forged' WHERE key='demo:B'",
        "UPDATE items SET kind='lane' WHERE key='demo:C'",
        "UPDATE items SET wait='answer' WHERE key='demo:D'",
        "UPDATE items SET operator=0 WHERE key='demo:E'",
        "UPDATE items SET kind='gate' WHERE key='demo:F'",
    ]:
        db.execute(statement)
print(json.dumps([clean, [untouched['kind'], untouched['operator']], w.store.verify_integrity()]))
"#,
    ) else {
        return;
    };
    assert_eq!(result[0], json!([]));
    assert_eq!(result[1], json!([null, null]));
    let problems = result[2].as_array().unwrap();
    for (key, field) in [
        ("demo:A", "lease_until"),
        ("demo:B", "writer_model"),
        ("demo:C", "kind"),
        ("demo:D", "wait"),
        ("demo:E", "operator"),
    ] {
        let matching: Vec<_> = problems
            .iter()
            .filter(|p| p["key"] == key && p["field"] == field)
            .collect();
        assert_eq!(matching.len(), 1, "{key} {field}: {problems:?}");
        if field == "writer_model" {
            assert_eq!(matching[0]["expected"], "m1");
            assert_eq!(matching[0]["got"], "forged");
        }
        if field == "kind" {
            assert_eq!(matching[0]["code"], "cache_mismatch");
        }
    }
    assert!(problems.iter().all(|problem| problem["key"] != "demo:F"));
}

#[test]
fn postgres_anchorer_ignores_uncommitted_heads_and_detects_rewrites() {
    let Some(result) = observe(
        r#"
from plangraph.keeper import anchor, anchord
from test_m2b_anchor import file_cfg, rec, _head
seed(w, [('A', [])])
cfg = file_cfg(root)
log = cfg['anchor_file']
a = anchor.Anchorer(cfg, clock=lambda: 1000.0)
a.record(w.conn, 'start')
seq, head = _head(w)
a.clock = lambda: 1000.0 + anchor.HOURLY_S
insert = """INSERT INTO events (seq,ts,type,payload,prev_hash,hash)
VALUES (%s,'2026-10-09T10:00:00Z','closed_on_decision','{}',%s,%s)"""
with psycopg.connect(dsn, autocommit=True) as other:
    other.execute(sql.SQL('SET search_path TO {}').format(schema))
    with other.transaction(force_rollback=True):
        other.execute(insert, (seq+1, head, 'f'*64))
        external = [a.tick(w.conn), anchor.latest(log)['seq']]
w.conn.execute('BEGIN')
try:
    w.conn.execute(insert.replace('%s', '?'), (seq+1, head, 'f'*64))
    same = [a.tick(w.conn), anchor.latest(log)['seq']]
finally:
    w.conn.execute('ROLLBACK')
with psycopg.connect(dsn, autocommit=True) as other:
    other.execute(sql.SQL('SET search_path TO {}').format(schema))
    other.execute('ALTER TABLE events DISABLE TRIGGER trg_events_append_only_update')
    other.execute('UPDATE events SET hash=%s WHERE seq=%s', ('e'*64,seq))
    other.execute(insert, (seq+1, 'e'*64, 'd'*64))
    other.execute('ALTER TABLE events ENABLE TRIGGER trg_events_append_only_update')
anchord.append(log, rec(seq+1,'d'*64))
try:
    anchor.check_start(w.conn, cfg)
except anchor.AnchorError as exc:
    refusal = str(exc)
else:
    refusal = None
print(json.dumps([seq, external, same, refusal]))
"#,
    ) else {
        return;
    };
    assert_eq!(result[1], json!([null, result[0]]));
    assert_eq!(result[2], json!([null, result[0]]));
    assert!(result[3].as_str().unwrap().contains("fork or rewrite"));
}

#[test]
fn postgres_oversight_accepts_legacy_nullable_alarms_and_missing_questions() {
    let Some(result) = observe(
        r#"
from plangraph.keeper import oversight
from test_oversight_checks import seed_needs_you, watermark
seed_needs_you(w)
now = w.store._iso(w.clock())
watermark(w, now)
with psycopg.connect(dsn, autocommit=True) as admin:
    admin.execute(sql.SQL('SET search_path TO {}').format(schema))
    admin.execute('DROP TABLE questions CASCADE')
    admin.execute('ALTER TABLE projector_alarms ALTER COLUMN workflow_id DROP NOT NULL, '
                  'ALTER COLUMN raised_at DROP NOT NULL, ALTER COLUMN detail DROP NOT NULL')
questions = oversight.r5_windows(w.conn, w.clock())
insert = ('INSERT INTO projector_alarms(id,kind,workflow_id,key,detail,raised_at) '
          'VALUES(?,?,?,?,?,?)')
w.conn.execute(insert, (9,'state_drift',None,'demo:Z','drifted',now))
nullable_workflow = oversight.r6_projector(w.conn, w.clock())
w.conn.execute('DELETE FROM projector_alarms')
for args in [
    (1,'state_drift','wf','demo:Z','drifted',None),
    (2,'state_drift','wf2','demo:Z','drifted',now),
    (3,'lease_gap','wf','demo:Y',None,now),
]:
    w.conn.execute(insert, args)
findings = oversight.run_checks(w.conn, w.clock())
alarms = sorted([row['key'],row['ts'],row['detail']] for row in findings if row['kind'] == 'reconcile_alarm')
print(json.dumps([questions, [[r['rule'],r['kind'],r['key']] for r in nullable_workflow], alarms, now]))
"#,
    ) else {
        return;
    };
    assert_eq!(result[0], json!([]));
    assert_eq!(
        result[1],
        json!([["R6", "reconcile_alarm", "state_drift:demo:Z"]])
    );
    assert_eq!(
        result[2],
        json!([
            ["lease_gap:demo:Y", result[3], ""],
            ["state_drift:demo:Z", "", "drifted"],
            ["state_drift:demo:Z", result[3], "drifted"],
        ])
    );
}

#[test]
fn postgres_admin_initializes_adds_and_revokes_principals_without_storing_cleartext() {
    let Some(result) = observe(
        r#"
import contextlib, hashlib, io
from plangraph.keeper.cli import main
from plangraph.keeper.db_pg import derive_schema
cfg = root / 'admin.json'
path = root / 'fresh.db'
name = derive_schema(path)
cfg.write_text(json.dumps({'backend':'postgres', 'db':str(path),'pg_schema':name}))
cfg.chmod(0o600)
def admin(*args):
    out = io.StringIO()
    with contextlib.redirect_stdout(out):
        code = main(['--config',str(cfg),'admin',*args])
    return code,out.getvalue()
with psycopg.connect(dsn, autocommit=True) as db:
    ident = sql.Identifier(name)
    try:
        init, out = admin('init','--router','router')
        token = out.splitlines()[-1].rsplit(' ',1)[-1]
        add, _ = admin('add-principal','writer','--role','l1','--projects','demo','--family','fixture')
        verify, integrity = admin('verify')
        revoke, _ = admin('revoke','writer')
        stored, = db.execute(sql.SQL("SELECT token_sha256 FROM {}.principals WHERE name='router'").format(ident)).fetchone()
        active, = db.execute(sql.SQL("SELECT active FROM {}.principals WHERE name='writer'").format(ident)).fetchone()
        tables = db.execute('SELECT tablename FROM pg_tables WHERE schemaname=%s', (name,)).fetchall()
        token_found = any(db.execute(
            sql.SQL('SELECT EXISTS (SELECT 1 FROM {}.{} AS row_data WHERE strpos(row_to_json(row_data)::text, %s) > 0)').format(ident, sql.Identifier(table)),
            (token,),
        ).fetchone()[0] for (table,) in tables)
        print(json.dumps([init,add,verify,revoke,integrity,stored == hashlib.sha256(token.encode()).hexdigest(),not token_found,active]))
    finally:
        db.execute(sql.SQL('DROP SCHEMA IF EXISTS {} CASCADE').format(ident))
"#,
    ) else {
        return;
    };
    assert_eq!(
        result,
        json!([0, 0, 0, 0, "chain and cache integrity ok\n", true, true, 0])
    );
}

#[test]
fn claim_metadata_preserves_the_postgres_contract() {
    let Some(result) = observe(
        r#"
from plangraph.keeper.db_pg import derive_schema
from test_worker_claim import make_repo, _metadata_claim
repo = make_repo(root)
values = []
for index, metadata in enumerate([False, True, 'typo', '', 'change', None, 1, [], {}]):
    scenario = root / ('claim-' + str(index))
    try:
        values.append(_metadata_claim(scenario, repo, 'postgres', metadata))
    finally:
        with psycopg.connect(dsn, autocommit=True) as db:
            ident = sql.Identifier(derive_schema(scenario / 'postgres' / 'keeper.db'))
            db.execute(sql.SQL('DROP SCHEMA IF EXISTS {} CASCADE').format(ident))
print(json.dumps([str(repo[0]), repo[1], values]))
"#,
    ) else {
        return;
    };
    let values = result[2].as_array().unwrap();
    for (index, claim) in values.iter().enumerate() {
        if !matches!(index, 0 | 1 | 3 | 4) {
            assert_eq!(claim, "validation", "fixture {index}");
        } else {
            let regression = index == 1;
            let read = if regression {
                json!(["fixtures/input.json"])
            } else {
                json!([])
            };
            assert_eq!(
                claim,
                &json!({
                    "card":"demo:C", "repo":result[0], "base_sha":result[1],
                    "check_cmd":"false", "allow":[], "prompt":"fix",
                    "check_kind": if regression { "regression" } else { "change" },
                    "forbid":read, "check_reads":read,
                    "smoke_checks": if regression { json!(["true"]) } else { json!([]) },
                    "exports": if regression { json!(["api"]) } else { json!([]) },
                    "heldout_cmd": if regression { "heldout" } else { "" },
                    "risk_tagged":regression,
                })
            );
        }
    }
}
