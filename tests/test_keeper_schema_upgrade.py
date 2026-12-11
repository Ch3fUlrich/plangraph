"""PostgreSQL keeper schema migrations."""
import os
import re
import sqlite3

import pytest

from keeper_util import PRINCIPALS, Clock, defn
from plangraph.keeper import auth, db as kdb, events as keeper_events, schema
from plangraph.keeper.store import Store

NEW = ("cards", "attempts", "decisions", "questions", "answers", "budget")
#: The RT-P1-EXEC-OWNERSHIP columns on ``items`` (SQLite v13, Postgres migration 7):
#: the owner triple plus -- sq5 -- the owner principal (fix 1) and the retired-run
#: fence (fix 2), both installed by the same presence-based v13 upgrade path.
EXEC_COLUMNS = ("exec_workflow_id", "exec_run_id", "exec_attempt",
                "exec_principal", "exec_retired_runs")

#: Postgres shape (CI only): ``PG_DSN`` names the service container.
PG_DSN = os.environ.get("PG_DSN")
needs_pg = pytest.mark.skipif(not PG_DSN,
                              reason="PG_DSN not set (Postgres service container)")


def make_main_jev_schema(path):
    """Build a database exactly as **main's** schema installed it (#96 RT-P1-JEV-SHADOW,
    merged as 0f588e1d): the merged DDL minus the exec-ownership columns this lane
    appends to ``items`` -- jev shadow present, exec columns absent."""
    exec_ddl = ("    exec_workflow_id TEXT,\n    exec_run_id      TEXT,\n"
                "    exec_attempt     INTEGER,\n    exec_principal   TEXT,\n"
                "    exec_retired_runs TEXT,\n")
    assert exec_ddl in schema.SCHEMA
    assert schema.JEV_DDL in schema.SCHEMA
    raw = sqlite3.connect(str(path), isolation_level=None)
    raw.executescript(schema.SCHEMA.replace(exec_ddl, ""))
    raw.close()


def items_columns(conn):
    return {row[1] for row in conn.execute("PRAGMA table_info(items)")}


@needs_pg
def test_pg_db_at_migration_6_jev_upgrades_to_7(monkeypatch, tmp_path):
    """Migration 6 retains JEV and gains the exec columns on upgrade."""
    import uuid

    import psycopg

    from plangraph.keeper import db_pg, schema_pg

    name = "t_schemaup_" + uuid.uuid4().hex[:12]
    raw = psycopg.connect(PG_DSN, autocommit=True, prepare_threshold=None)

    def columns():
        return {row[0] for row in raw.execute(
            "SELECT column_name FROM information_schema.columns"
            " WHERE table_schema=%s AND table_name='items'", (name,))}

    def jev_tables():
        return {row[0] for row in raw.execute(
            "SELECT table_name FROM information_schema.tables"
            " WHERE table_schema=%s", (name,))}

    try:
        full = schema_pg.MIGRATIONS
        assert [m.version for m in full] == list(range(1, schema_pg.LATEST + 1))
        # main's shipped shape: migrations 1..6 (jev_shadow in 6), exec columns not yet.
        monkeypatch.setattr(schema_pg, "MIGRATIONS", full[:6])
        assert db_pg.migrate(raw, name) == [1, 2, 3, 4, 5, 6]
        assert "jev_shadow" in jev_tables()
        assert not set(EXEC_COLUMNS) & columns()
        # Opening the old schema is refused before the migration runs.
        path = tmp_path / "pg-jev.db"
        with pytest.raises(RuntimeError, match=f"code needs {schema_pg.LATEST}:"):
            kdb.open_db(path, create=False, backend="postgres", dsn=PG_DSN, schema=name)
        # Apply migration 7 and all later steps through the admin migrator.
        monkeypatch.setattr(schema_pg, "MIGRATIONS", full)
        assert db_pg.migrate(raw, name) == list(range(7, schema_pg.LATEST + 1))
        assert set(EXEC_COLUMNS) <= columns()
        assert "jev_shadow" in jev_tables()
        assert "landing_stages" in jev_tables()
        assert [row[0] for row in raw.execute(
            "SELECT version FROM schema_migrations ORDER BY version")] == list(range(1, schema_pg.LATEST + 1))
        kdb.open_db(path, create=False, backend="postgres", dsn=PG_DSN, schema=name).close()
    finally:
        raw.execute(f'DROP SCHEMA IF EXISTS "{name}" CASCADE')
        raw.close()


#: RT-P1-BUS tables (SQLite v15/v16, PG Migration 9) and main's oversight pair (v14 / Migration 8).
BUS_TABLES = {"messages", "message_nonces", "message_envelopes", "message_acks", "bus_hosts"}
OVERSIGHT_TABLES = {"oversight_tokens", "oversight_ops"}


@needs_pg
def test_pg_fresh_and_main_migration_8_upgrade_to_9(monkeypatch, tmp_path):
    import uuid

    import psycopg

    from plangraph.keeper import db_pg, schema_pg

    raw = psycopg.connect(PG_DSN, autocommit=True, prepare_threshold=None)
    fresh = "t_schemaup_" + uuid.uuid4().hex[:12]
    name = "t_schemaup_" + uuid.uuid4().hex[:12]

    def pg_tables(schema_name):
        return {row[0] for row in raw.execute(
            "SELECT table_name FROM information_schema.tables"
            " WHERE table_schema=%s", (schema_name,))}

    try:
        full = schema_pg.MIGRATIONS
        expected = BUS_TABLES | OVERSIGHT_TABLES | {"alerts", "alert_log", "landing_stages", "landing_trains", "landing_ci_jobs", "landing_claim_bases"}
        assert db_pg.migrate(raw, fresh) == list(range(1, schema_pg.LATEST + 1))
        assert expected <= pg_tables(fresh)

        monkeypatch.setattr(schema_pg, "MIGRATIONS", full[:8])
        assert db_pg.migrate(raw, name) == list(range(1, 9))
        assert OVERSIGHT_TABLES <= pg_tables(name)
        assert not (expected - OVERSIGHT_TABLES) & pg_tables(name)
        raw.execute("INSERT INTO outbox_seen VALUES (%s, 7, 'heartbeat', NULL, 'ok', 'then')",
                    ("01" * 16,))
        monkeypatch.setattr(schema_pg, "MIGRATIONS", full)
        path = tmp_path / "pg-main.db"
        with pytest.raises(RuntimeError, match=f"code needs {schema_pg.LATEST}:"):
            kdb.open_db(path, create=False, backend="postgres", dsn=PG_DSN, schema=name)
        assert db_pg.migrate(raw, name) == list(range(9, schema_pg.LATEST + 1))
        assert expected <= pg_tables(name)
        kdb.open_db(path, create=False, backend="postgres", dsn=PG_DSN, schema=name).close()
        assert raw.execute("SELECT token_id,request_hash,result FROM op_receipts WHERE entry_id=%s",
                           ("01" * 16,)).fetchone() == (7, None, "ok")
    finally:
        raw.execute(f'DROP SCHEMA IF EXISTS "{fresh}" CASCADE')
        raw.execute(f'DROP SCHEMA IF EXISTS "{name}" CASCADE')
        raw.close()


def test_open_without_create_still_refuses_a_non_keeper_file(tmp_path):
    path = tmp_path / "empty.db"
    assert not path.exists()
    with pytest.raises(RuntimeError):
        kdb.open_db(path)


def _incident_migration_window(steps):
    position = next(index for index, step in enumerate(steps)
                    if step.name == "item incident log index")
    return steps[:position], [step.version for step in steps[position:]]


@pytest.mark.parametrize("incident_version,last_version", [(15, 15), (22, 24)])
def test_incident_migration_window_uses_the_index_step(incident_version, last_version):
    from plangraph.keeper.schema_pg import Migration

    steps = tuple(Migration(
        number, "item incident log index" if number == incident_version else "other step", "")
        for number in range(1, last_version + 1))
    previous, pending = _incident_migration_window(steps)
    assert [step.version for step in previous] == list(range(1, incident_version))
    assert pending == list(range(incident_version, last_version + 1))


@needs_pg
def test_pg_incident_index_upgrade_preserves_existing_keeper(tmp_path, monkeypatch):
    import uuid

    import psycopg

    from plangraph.keeper import db_pg, schema_pg, store_create

    name = "t_schemaup_" + uuid.uuid4().hex[:12]
    path = tmp_path / "pg-incidents.db"
    previous, pending = _incident_migration_window(schema_pg.MIGRATIONS)
    with psycopg.connect(PG_DSN, autocommit=True) as raw:
        try:
            with monkeypatch.context() as old:
                old.setattr(schema_pg, "MIGRATIONS", previous)
                conn = kdb.open_db(path, create=True, backend="postgres",
                                   dsn=PG_DSN, schema=name)
            try:
                token = auth.add_principal(conn, "router", "router", [])
                owner = auth.authenticate(conn, token)
                store = Store(conn, clock=Clock())
                with monkeypatch.context() as old:
                    old.setattr(store_create, "_ITEM_COLUMNS", tuple(
                        column for column in store_create._ITEM_COLUMNS if column != "design_ref"))
                    store.create_items(owner, [defn("A"), defn("GOAL", ["A"], kind="goal")])
                history = keeper_events.read_events(conn)
                assert conn.execute("SELECT to_regclass('idx_events_incidents')").fetchone()[0] is None
            finally:
                conn.close()
            assert db_pg.migrate(raw, name) == pending
            assert db_pg.migrate(raw, name) == []
            conn = kdb.open_db(path, backend="postgres", dsn=PG_DSN, schema=name)
            try:
                assert conn.execute("SELECT to_regclass('idx_events_incidents')").fetchone()[0]
                assert keeper_events.read_events(conn) == history
                store = Store(conn, clock=Clock())
                owner = auth.authenticate(conn, token)
                report = store.incident(owner, "demo:A", "after upgrade")
                assert store.show(owner, "demo:A")["incidents"] == [
                    {field: report[field] for field in ("text", "at", "author")}]
                assert store.verify_integrity() == []
            finally:
                conn.close()
        finally:
            raw.execute(f'DROP SCHEMA IF EXISTS "{name}" CASCADE')


@needs_pg
def test_pg_migration_28_replaces_an_optional_legacy_stage_constraint(monkeypatch):
    import uuid

    import psycopg

    from plangraph.keeper import db_pg, schema_pg

    name = "t_schemaup_" + uuid.uuid4().hex[:12]
    with psycopg.connect(PG_DSN, autocommit=True) as raw:
        try:
            with monkeypatch.context() as old:
                old.setattr(schema_pg, "MIGRATIONS", tuple(
                    step for step in schema_pg.MIGRATIONS if step.version < 28))
                assert db_pg.migrate(raw, name) == list(range(1, 28))
            raw.execute("ALTER TABLE landing_stages DROP CONSTRAINT landing_stages_stage_check")
            assert db_pg.migrate(raw, name)[0] == 28
            assert db_pg.migrate(raw, name) == []
            definition, = raw.execute(
                "SELECT pg_get_constraintdef(oid) FROM pg_constraint "
                "WHERE conrelid = 'landing_stages'::regclass AND contype = 'c' "
                "AND conname = 'landing_stages_kind_check'"
            ).fetchone()
            assert all(f"'{stage}'" in definition for stage in schema.LANDING_STAGE_NAMES)
        finally:
            raw.execute(f'DROP SCHEMA IF EXISTS "{name}" CASCADE')
