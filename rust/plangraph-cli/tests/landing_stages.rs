#![cfg(unix)]

#[cfg(test)]
#[path = "../../test_support/python.rs"]
mod test_python;

use serde_json::{json, Value};
use std::path::Path;

#[test]
fn keeper_stage_rows_survive_retry_and_upgrade_in_timeline_order() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let temp = tempfile::tempdir().unwrap();
    let stages = [
        "writing",
        "review",
        "fast_checks",
        "push",
        "ci",
        "delta_review",
        "go",
        "merge",
        "host_sync",
    ];
    let head = "a".repeat(40);
    let mut rows: Vec<_> = stages
        .iter()
        .enumerate()
        .map(|(i, stage)| {
            json!([
                "example/repo",
                "train-1",
                stage,
                1,
                head,
                i * 10,
                i * 10 + 5
            ])
        })
        .collect();
    rows.push(json!([
        "example/repo",
        "train-1",
        "host_sync",
        2,
        head,
        100,
        105
    ]));
    for (i, stage) in [
        "claim",
        "worktree",
        "write",
        "fix",
        "ci_class",
        "train_join",
    ]
    .into_iter()
    .enumerate()
    {
        rows.push(json!([
            "example/repo",
            "train-1",
            stage,
            1,
            head,
            110 + i,
            115 + i
        ]));
    }
    let fixture = r#"
import json, sqlite3, sys
from importlib.resources import files
from plangraph.keeper.db import open_db
from plangraph.keeper.copy_to_pg import _open_source
from plangraph.keeper.auth import Principal, add_principal
from plangraph.keeper.errors import Refused
from plangraph.keeper.schema_pg import MIGRATIONS
from plangraph.keeper.store import Store

path, encoded = sys.argv[1:]
rows = json.loads(encoded)
open_db(path, create=True, backend="sqlite").close()
sql = files("plangraph.keeper")
insert = sql.joinpath("landing_stage_insert.sql").read_text(encoding="utf-8")
legacy, new = rows[:10], rows[10:]
with sqlite3.connect(path) as before:
    before.execute("DROP TABLE landing_stages")
    before.executescript(MIGRATIONS[17].sql.replace(' COLLATE "C"', ""))
    before.executemany(insert, reversed(legacy))
conn = open_db(path, backend="sqlite")
store = Store(conn)
principal = Principal("fixture", "router")
add_principal(conn, principal.name, principal.role, [])
fields = ("repo", "batch_key", "stage", "attempt", "head", "started_at_ms", "ended_at_ms")
for row in reversed(new):
    body = dict(zip(fields, row), action="stage")
    assert store.land(principal, body) == {"stage": row[2], "attempt": row[3]}
def require_validation(action, message):
    try:
        store.land(principal, action)
    except Refused as exc:
        assert exc.code == "validation" and message in str(exc)
    else:
        raise AssertionError(message)

require_validation(dict(body, stage="unexpected"), "unknown landing stage")
ci = dict(action="ci_timings", repo="example/repo", batch_key="ci-fixture",
          run_id=42, run_attempt=1, run_conclusion="success", jobs=[],
          stage=dict(stage="ci", attempt=1, head=rows[0][4], started_at_ms=200, ended_at_ms=300))
assert store.land(principal, ci) == {"stage": "ci", "attempt": 1}
require_validation(dict(ci, stage=dict(ci["stage"], stage="ci_class")), "CI timing needs a CI stage")
duplicate = rows[0][:4] + ["b" * 40, 500, 600]
conn.execute(insert, duplicate)
conn.execute(insert, ["example/repo", "train-2", *rows[0][2:]])
conn.execute(insert, ["other/repo", "train-1", *rows[0][2:]])
conn.close()
with open_db(path, backend="sqlite") as reopened:
    assert reopened.execute(
        "SELECT count(*) FROM landing_stages WHERE repo=? AND batch_key=?",
        ("example/repo", "train-1"),
    ).fetchone()[0] == len(rows)
source, tables = _open_source(path)
assert "landing_stages" in tables
query = sql.joinpath("landing_stage_list.sql").read_text(encoding="utf-8")
result = source.execute(query, ("example/repo", "train-1"))
print(json.dumps([tuple(row) for row in result]))
"#;
    let output = test_python::command()
        .env("PYTHONPATH", repo.join("src"))
        .arg("-c")
        .arg(fixture)
        .arg(temp.path().join("keeper.db"))
        .arg(serde_json::to_string(&rows).unwrap())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let actual: Vec<Value> = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(actual, rows);
}
