"""``pg admin copy-to-pg`` (W3): SQLite keeper snapshot -> empty Postgres keeper.

The dry-run, refusal and argument tests run on SQLite alone (also inside the Postgres CI
job, where the module name keeps it collected). Target schema upgrade and full
``--apply`` tests need ``PG_DSN``.
"""
import hashlib
import json
import os
import sqlite3

import pytest

from plangraph.keeper import cli, config, db as kdb, events as keeper_events
from keeper_util import World
from plangraph.keeper import copy_to_pg
RULE_TABLES = ("placement_rule_revision", "placement_rule_values", "placement_rule_audit")
from test_keeper_pg_parity import replay

DSN = os.environ.get("PG_DSN")
needs_pg = pytest.mark.skipif(not DSN, reason="PG_DSN not set (Postgres service container)")

TABLES = ("events", "items", "evidence", "edges", "principals", "aliases", "run_tokens",
          "outbox_seen", "audit_log", "audit_findings",
          "cards", "attempts", "decisions", "questions", "answers", "budget", "metrics",
          "projector_applied", "projector_watermark", "projector_alarms", "merge_locks",
          "jev_shadow", "messages", "placement_rule_revision", "placement_rule_values",
          "placement_rule_audit")


@pytest.fixture
def source(tmp_path):
    """A seeded SQLite keeper file (closed, checkpointed) from the parity workload."""
    d = tmp_path / "src"
    d.mkdir()
    w = World(d, backend="sqlite")
    replay(w)
    w.close()
    with sqlite3.connect(w.path) as raw:
        raw.execute('INSERT INTO placement_rule_revision VALUES (1,7)')
        raw.execute("INSERT INTO placement_rule_values VALUES ('fleet','','key','9')")
        raw.execute("INSERT INTO placement_rule_audit VALUES (7,'actor','{}',NULL,'now')")
    raw.execute('PRAGMA wal_checkpoint(TRUNCATE)')
    raw.close()
    return w.path


@pytest.fixture
def cfg_path(tmp_path):
    d = tmp_path / "target"
    d.mkdir()
    path = d / "keeper.json"
    path.write_text(json.dumps({"db": str(d / "keeper.db"), "snapshot": str(d / "plan.json"),
                                "bind": "127.0.0.1:0"}), encoding="utf-8")
    os.chmod(path, 0o600)
    return path


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def test_copy_includes_placement_tables(tmp_path):
    path = tmp_path / "source.db"
    with sqlite3.connect(path) as raw:
        raw.executescript('CREATE TABLE events(x); CREATE TABLE items(x);')
        for table in RULE_TABLES:
            raw.execute(f'CREATE TABLE "{table}"(x)')
            raw.execute(f'INSERT INTO "{table}" VALUES(1)')
    conn, tables = copy_to_pg._open_source(path)
    conn.close()
    assert set(RULE_TABLES) <= set(tables)
    with sqlite3.connect(path) as raw:
        raw.execute('CREATE TABLE unexpected(x)')
        raw.execute('INSERT INTO unexpected VALUES(1)')
    with pytest.raises(copy_to_pg.CopyError, match="does not know: unexpected"):
        copy_to_pg._open_source(path)


@pytest.mark.parametrize('table', RULE_TABLES)
def test_copy_verification_rejects_changed_values(source, table):
    src, _ = copy_to_pg._open_source(source)
    target = sqlite3.connect(':memory:')
    try:
        src.backup(target)
        copy_to_pg._verify_table(src, target, table)
        if table == 'placement_rule_audit':
            target.execute('DROP TRIGGER trg_placement_rule_audit_no_update')
        column = {'placement_rule_revision': 'revision', 'placement_rule_values': 'value',
                  'placement_rule_audit': 'actor'}[table]
        target.execute(f'UPDATE {table} SET {column}=?', (8 if column == 'revision' else 'changed',))
        with pytest.raises(copy_to_pg.CopyError, match=f'copied table {table} differs'):
            copy_to_pg._verify_table(src, target, table)
    finally:
        src.close()
        target.close()


def raw_counts(path):
    raw = sqlite3.connect(f"file:{path}?mode=ro", uri=True)
    try:
        have = {r[0] for r in raw.execute("SELECT name FROM sqlite_master WHERE type='table'")}
        counts = {t: raw.execute(f"SELECT COUNT(*) FROM {t}").fetchone()[0]
                  for t in TABLES if t in have}
        seq, digest = raw.execute("SELECT seq, hash FROM events ORDER BY seq DESC LIMIT 1").fetchone()
    finally:
        raw.close()
    return counts, (seq, digest)


def copy(cfg_path, *argv):
    return cli.main(["--config", str(cfg_path), "admin", "copy-to-pg", *argv])


def test_dry_run_reports_counts_and_head(source, cfg_path, tmp_path, capsys):
    before = sha(source)
    counts, head = raw_counts(source)
    assert counts["events"] > 10 and counts["cards"] and counts["attempts"] and counts["answers"]
    assert copy(cfg_path, "--dry-run", "--src", str(source)) == 0
    out = capsys.readouterr().out
    assert sha(source) == before                                  # the source is never written
    rows = {line.split()[0]: line.split()[1] for line in out.splitlines()
            if line.split() and line.split()[0] in counts}
    assert rows == {t: str(n) for t, n in counts.items()}
    assert f"seq={head[0]} hash={head[1]}" in out
    assert "source chain ok" in out
    assert str(tmp_path) not in out                               # no paths in the report


def test_dry_run_is_deterministic(source, cfg_path, capsys):
    assert copy(cfg_path, "--dry-run", "--src", str(source)) == 0
    first = capsys.readouterr().out
    assert copy(cfg_path, "--dry-run", "--src", str(source)) == 0
    assert capsys.readouterr().out == first


def test_dry_run_flags_a_tampered_chain(source, cfg_path, tmp_path, capsys):
    bad = tmp_path / "tampered.db"
    src = sqlite3.connect(f"file:{source}?mode=ro", uri=True)
    dst = sqlite3.connect(bad)
    src.backup(dst)
    src.close()
    dst.execute("DROP TRIGGER trg_events_append_only_update")
    dst.execute("UPDATE events SET payload = '{\"forged\": 1}' WHERE seq = 3")
    dst.commit()
    dst.close()
    assert copy(cfg_path, "--dry-run", "--src", str(bad)) != 0
    captured = capsys.readouterr()
    assert "hash_mismatch" in captured.err and "broken" in captured.err
    assert "source chain ok" not in captured.out


def test_dry_run_flags_a_tampered_messages_chain(source, cfg_path, tmp_path, capsys):
    bad = tmp_path / "tampered_msg.db"
    src = sqlite3.connect(f"file:{source}?mode=ro", uri=True)
    dst = sqlite3.connect(bad)
    src.backup(dst)
    src.close()
    conn = kdb.open_db(bad, backend="sqlite")  # the copy tool's SOURCE is always SQLite
    from keeper_util import Clock
    from plangraph.keeper import auth
    from plangraph.keeper.store import Store
    token = auth.add_principal(conn, "router_tmp", "router", [])
    st = Store(conn, clock=Clock())
    st.post_message(auth.authenticate(conn, token), **{
        "from": "relay", "to": "keeper", "body": {"m": 1},
        "trace_id": "t1", "key": "k1",
    })
    conn.close()
    raw = sqlite3.connect(bad)
    raw.execute("DROP TRIGGER trg_messages_no_update")
    raw.execute("UPDATE messages SET body = '\"tampered\"' WHERE seq = 1")
    raw.commit()
    raw.close()
    assert copy(cfg_path, "--dry-run", "--src", str(bad)) != 0
    captured = capsys.readouterr()
    assert "hash_mismatch" in captured.err and "messages chain is broken" in captured.err
    assert "source chain ok" not in captured.out


def test_missing_or_foreign_source_is_refused(cfg_path, tmp_path, capsys):
    assert copy(cfg_path, "--dry-run", "--src", str(tmp_path / "absent.db")) == 2
    other = tmp_path / "other.db"
    sqlite3.connect(other).close()
    assert copy(cfg_path, "--dry-run", "--src", str(other)) == 2
    err = capsys.readouterr().err
    assert "not found" in err and "not a keeper database" in err and str(tmp_path) not in err


def test_dry_run_and_apply_are_mutually_exclusive(cfg_path, capsys):
    with pytest.raises(SystemExit) as both:
        copy(cfg_path, "--dry-run", "--apply")
    assert both.value.code == 2
    with pytest.raises(SystemExit) as neither:
        copy(cfg_path)
    assert neither.value.code == 2


def test_apply_without_dsn_is_a_clear_error(source, cfg_path, monkeypatch, capsys):
    monkeypatch.delenv("PG_DSN", raising=False)
    assert copy(cfg_path, "--apply", "--src", str(source)) == 2
    err = capsys.readouterr().err
    assert "DSN" in err and "PG_DSN" in err and "://" not in err


def test_apply_never_prints_the_dsn(source, cfg_path, monkeypatch, capsys):
    secret = "s3cr3t-pw"
    monkeypatch.setenv("PG_DSN", f"postgresql://keeper:{secret}@127.0.0.1:1/nope")
    assert copy(cfg_path, "--apply", "--src", str(source)) == 2
    captured = capsys.readouterr()
    assert secret not in captured.out + captured.err and "keeper:" not in captured.err


@needs_pg
def test_apply_copies_verbatim_and_refuses_a_second_run(source, cfg_path, capsys):
    from plangraph.keeper import db_pg
    cfg = config.load_config(cfg_path)
    counts, head = raw_counts(source)
    before = sha(source)
    try:
        assert copy(cfg_path, "--apply", "--src", str(source)) == 0
        out = capsys.readouterr().out
        assert "copied and verified" in out and sha(source) == before
        conn = kdb.open_db(cfg.db, backend="postgres", dsn=DSN)
        try:
            got = {t: conn.execute(f"SELECT COUNT(*) FROM {t}").fetchone()[0] for t in counts}
            assert got == counts
            last = conn.execute("SELECT seq, hash FROM events ORDER BY seq DESC LIMIT 1").fetchone()
            assert (last[0], last[1]) == head
            assert keeper_events.verify_chain(conn) == []
            # every events row is byte-identical to the source
            raw = sqlite3.connect(f"file:{source}?mode=ro", uri=True)
            want = [tuple(r) for r in raw.execute(
                "SELECT seq,ts,actor,role,model,key,type,payload,prev_hash,hash FROM events ORDER BY seq")]
            raw.close()
            have = [tuple(r) for r in conn.execute(
                "SELECT seq,ts,actor,role,model,key,type,payload,prev_hash,hash FROM events ORDER BY seq")]
            assert have == want
            # triggers are back on, and identity ids continue after the copied maximum
            with pytest.raises(Exception):
                conn.execute("UPDATE events SET type = 'x' WHERE seq = 1")
            conn.execute("INSERT INTO audit_log(ts,actor,action,ok) VALUES('t','a','probe',1)")
            top = conn.execute("SELECT MAX(id) FROM audit_log").fetchone()[0]
            raw = sqlite3.connect(f"file:{source}?mode=ro", uri=True)
            src_top = raw.execute("SELECT MAX(id) FROM audit_log").fetchone()[0]
            raw.close()
            assert top == src_top + 1
        finally:
            conn.close()
        assert copy(cfg_path, "--apply", "--src", str(source)) == 2
        assert "not empty" in capsys.readouterr().err
    finally:
        import psycopg
        with psycopg.connect(DSN, autocommit=True) as raw:
            raw.execute(f'DROP SCHEMA IF EXISTS "{db_pg.derive_schema(cfg.db)}" CASCADE')


PROJECTOR_ROWS = (
    "INSERT INTO projector_applied(workflow_id,run_id,activity_id,attempt,kind,key,n,applied_at)"
    " VALUES('wf-1','run-1','act-1',1,'attempt','plan:a',3,'2026-01-01T00:00:00Z'),"
    "('wf-1','run-1','act-1',1,'state','plan:a',NULL,'2026-01-01T00:00:01Z')",
    "INSERT INTO projector_watermark(workflow_id,run_id,run_ord,event_id,status,plan_key,updated_at)"
    " VALUES('wf-1','run-1',2,17,'running','plan:a','2026-01-01T00:00:02Z')",
    "INSERT INTO projector_alarms(id,kind,workflow_id,key,detail,raised_at,cleared_at)"
    " VALUES(4,'drift','wf-1','plan:a','d','2026-01-01T00:00:03Z',NULL),"
    "(9,'drift','wf-1','plan:b','e','2026-01-01T00:00:04Z','2026-01-01T00:00:05Z')",
)
PROJECTOR_TABLES = ("projector_applied", "projector_watermark", "projector_alarms")


@needs_pg
def test_projector_tables_are_counted_and_copied_verbatim(source, cfg_path, capsys):
    from plangraph.keeper import db_pg
    cfg = config.load_config(cfg_path)
    raw = sqlite3.connect(str(source), isolation_level=None)
    try:
        for stmt in PROJECTOR_ROWS:
            raw.execute(stmt)
        raw.execute("PRAGMA wal_checkpoint(TRUNCATE)")
        order = {"projector_applied": "workflow_id,run_id,activity_id,attempt,kind",
                 "projector_watermark": "workflow_id", "projector_alarms": "id"}
        want = {t: [tuple(r) for r in raw.execute(f"SELECT * FROM {t} ORDER BY {order[t]}")]
                for t in PROJECTOR_TABLES}
    finally:
        raw.close()
    counts, _ = raw_counts(source)
    assert [counts[t] for t in PROJECTOR_TABLES] == [2, 1, 2]
    try:
        assert copy(cfg_path, "--dry-run", "--src", str(source)) == 0
        rows = {line.split()[0]: line.split()[1] for line in capsys.readouterr().out.splitlines()
                if line.split() and line.split()[0] in PROJECTOR_TABLES}
        assert rows == {t: str(counts[t]) for t in PROJECTOR_TABLES}
        assert copy(cfg_path, "--apply", "--src", str(source)) == 0
        assert "copied and verified" in capsys.readouterr().out
        conn = kdb.open_db(cfg.db, backend="postgres", dsn=DSN)
        try:
            for t in PROJECTOR_TABLES:
                assert conn.execute(f"SELECT COUNT(*) FROM {t}").fetchone()[0] == counts[t]
                have = [tuple(r) for r in conn.execute(
                    f"SELECT * FROM {t} ORDER BY {order[t]}")]
                assert have == want[t]
        finally:
            conn.close()
        assert copy(cfg_path, "--apply", "--src", str(source)) == 2
        assert "not empty" in capsys.readouterr().err
    finally:
        import psycopg
        with psycopg.connect(DSN, autocommit=True) as pg:
            pg.execute(f'DROP SCHEMA IF EXISTS "{db_pg.derive_schema(cfg.db)}" CASCADE')


@needs_pg
def test_pg_landing_stage_upgrade_preserves_historical_rows(tmp_path, monkeypatch):
    from contextlib import closing
    from uuid import uuid4

    import psycopg

    from plangraph.keeper import auth, db_pg, schema_pg
    from plangraph.keeper.errors import Refused
    from plangraph.keeper.store import Store

    namespace = "t_landing_upgrade_" + uuid4().hex[:12]
    path = tmp_path / "keeper.db"
    opts = dict(backend="postgres", dsn=DSN, schema=namespace)
    old_names = ("writing", "review", "fast_checks", "push", "ci",
                 "delta_review", "go", "merge", "host_sync", "host_sync")
    historical = [("example/repo", "train-1", stage, 2 if i == 9 else 1,
                   "a" * 40, i * 10, i * 10 + 5)
                  for i, stage in enumerate(old_names)]
    insert = "INSERT INTO landing_stages VALUES (?,?,?,?,?,?,?)"
    with psycopg.connect(DSN, autocommit=True) as raw:
        try:
            with monkeypatch.context() as before:
                before.setattr(schema_pg, "MIGRATIONS", tuple(
                    step for step in schema_pg.MIGRATIONS if step.version < 28))
                with closing(kdb.open_db(path, create=True, **opts)) as conn:
                    auth.add_principal(conn, "router", "router", [])
                    for row in reversed(historical):
                        conn.execute(insert, row)
                    example = historical[0]
                    with pytest.raises(psycopg.errors.CheckViolation):
                        conn.execute(insert, (*example[:2], "claim", *example[3:]))

            assert db_pg.migrate(raw, namespace) == list(range(28, schema_pg.LATEST + 1))
            with closing(kdb.open_db(path, **opts)) as conn:
                principal = auth.get_principal(conn, "router")
                store = Store(conn)
                repo, batch = historical[0][:2]
                key = dict(repo=repo, batch_key=batch)
                timeline = dict(key, action="timeline")
                fields = ("repo", "batch_key", "stage", "attempt", "head", "started_at_ms", "ended_at_ms")

                def stage_rows():
                    return [tuple(row[field] for field in fields)
                            for row in store.land(principal, timeline)["stages"]]

                assert stage_rows() == historical
                names = ("claim", "worktree", "write", "fix", "ci_class", "train_join")
                new = [(repo, batch, stage, 1, "b" * 40, 100 + i, 101 + i)
                       for i, stage in enumerate(names)]
                for row in new:
                    body = dict(zip(fields, row), action="stage")
                    assert store.land(principal, body) == {"stage": row[2], "attempt": 1}
                with pytest.raises(Refused, match="unknown landing stage"):
                    store.land(principal, dict(body, stage="unexpected"))
                with pytest.raises(psycopg.errors.CheckViolation):
                    repo, batch, _, *details = new[0]
                    conn.execute(insert, (repo, batch, "unexpected", *details))
                assert stage_rows() == historical + new
        finally:
            raw.execute(f'DROP SCHEMA IF EXISTS "{namespace}" CASCADE')
