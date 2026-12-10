"""Postgres backend units that need no server: translation, rows, selection, schema parity."""
import re
import sqlite3
from pathlib import Path

import pytest

from plangraph.keeper import config as config_mod, db as kdb, db_pg, schema, schema_pg
from plangraph.keeper import schema_pg_spawner
from plangraph.keeper import store_host_samples
from plangraph.projector import ddl as projector_ddl


# ----------------------------------------------------------------- translation
def test_placeholders_become_percent_s():
    assert db_pg.translate("SELECT 1 FROM t WHERE a=? AND b=?") == \
        "SELECT 1 FROM t WHERE a=%s AND b=%s"


def test_question_mark_inside_a_literal_is_kept():
    sql = "INSERT INTO t(a,b) VALUES(?, 'why?')"
    assert db_pg.translate(sql) == "INSERT INTO t(a,b) VALUES(%s, 'why?')"


def test_escaped_quote_inside_a_literal():
    assert db_pg.translate("SELECT 'it''s ?', ?") == "SELECT 'it''s ?', %s"


def test_literal_percent_is_escaped_when_params_follow():
    assert db_pg.translate("SELECT '100%' WHERE a=?") == "SELECT '100%%' WHERE a=%s"


def test_no_placeholders_leaves_percent_alone():
    assert db_pg.translate("SELECT '100%'", has_params=False) == "SELECT '100%'"


def test_begin_immediate_is_a_begin_plus_lock():
    assert db_pg.translate_control("BEGIN IMMEDIATE") == "begin"
    assert db_pg.translate_control("  commit ") == "commit"
    assert db_pg.translate_control("ROLLBACK") == "rollback"
    assert db_pg.translate_control("SELECT 1") is None


def test_bool_params_become_ints():
    assert db_pg.adapt_params((True, False, 3, "x", None)) == (1, 0, 3, "x", None)


# ------------------------------------------------------------------------ rows
def test_pgrow_behaves_like_sqlite_row():
    row = db_pg.PgRow(("a", "b"), (1, "two"))
    assert row[0] == 1 and row["b"] == "two" and row[-1] == "two"
    assert row.keys() == ["a", "b"] and list(row) == [1, "two"] and len(row) == 2
    assert dict(row) == {"a": 1, "b": "two"}
    a, b = row
    assert (a, b) == (1, "two")
    with pytest.raises(IndexError):
        row[2]
    with pytest.raises(KeyError):
        row["zzz"]


def test_pgrow_equality_with_tuples_and_rows():
    assert db_pg.PgRow(("a",), (1,)) == db_pg.PgRow(("a",), (1,))
    assert db_pg.PgRow(("a",), (1,)) != db_pg.PgRow(("a",), (2,))


# ------------------------------------------------------------------- DDL guard
@pytest.mark.parametrize("sql", [
    "CREATE TABLE x(a)", "  drop table items", "ALTER TABLE items ADD c TEXT",
    "TRUNCATE events", "GRANT ALL ON items TO PUBLIC", "COPY items FROM STDIN",
    "SET search_path TO evil", "RESET ALL", "DROP TRIGGER trg_events_append_only_update ON events",
    "CREATE OR REPLACE FUNCTION f() RETURNS int AS 'select 1' LANGUAGE sql",
])
def test_ddl_guard_refuses(sql):
    with pytest.raises(db_pg.DdlDenied):
        db_pg.guard(sql)


@pytest.mark.parametrize("sql", [
    "SELECT * FROM items", "INSERT INTO events(a) VALUES(?)",
    "UPDATE items SET state='open'", "DELETE FROM edges WHERE src=?", "BEGIN IMMEDIATE",
    "SELECT 'create table'",
])
def test_ddl_guard_allows_dml(sql):
    db_pg.guard(sql)


# -------------------------------------------------------------- name hygiene
def test_schema_name_is_derived_from_the_path_and_stable(tmp_path):
    one = db_pg.derive_schema(tmp_path / "a" / "keeper.db")
    assert one == db_pg.derive_schema(tmp_path / "a" / "keeper.db")
    assert one != db_pg.derive_schema(tmp_path / "b" / "keeper.db")
    assert re.fullmatch(r"k_[0-9a-f]{20}", one)


@pytest.mark.parametrize("bad", ["", "a b", "x;drop", "Robert\"", "1abc", "a" * 64, "pg_x"])
def test_schema_name_validation_refuses(bad):
    with pytest.raises(ValueError):
        db_pg.check_schema(bad)


def test_schema_name_validation_accepts():
    assert db_pg.check_schema("keeper_2") == "keeper_2"


def test_dsn_is_redacted_in_errors():
    text = db_pg.redact("could not connect: postgresql://u:s3cret@host/db failed")
    assert "s3cret" not in text and "host" not in text


# ---------------------------------------------------------------- selection
def test_default_backend_is_sqlite(monkeypatch):
    monkeypatch.delenv("PG_KEEPER_BACKEND", raising=False)
    monkeypatch.setenv("PG_DSN", "postgresql://127.0.0.1/x")   # a DSN alone selects nothing
    assert kdb.select_backend() == "sqlite"


def test_env_selects_postgres(monkeypatch):
    monkeypatch.setenv("PG_KEEPER_BACKEND", "postgres")
    assert kdb.select_backend() == "postgres"
    assert kdb.select_backend("sqlite") == "sqlite"          # explicit wins over env


def test_unknown_backend_is_refused():
    with pytest.raises(ValueError):
        kdb.select_backend("mysql")


def test_config_carries_backend_options(tmp_path, monkeypatch):
    monkeypatch.delenv("PG_KEEPER_BACKEND", raising=False)
    monkeypatch.delenv("PG_DSN", raising=False)
    cfg = config_mod.Config({}, tmp_path)
    assert cfg.db_options == {}
    cfg = config_mod.Config({"backend": "postgres", "dsn": "postgresql://127.0.0.1/x",
                             "pg_schema": "keeper"}, tmp_path)
    assert cfg.db_options == {"backend": "postgres", "dsn": "postgresql://127.0.0.1/x",
                              "schema": "keeper"}
    assert "127.0.0.1" not in repr(cfg)                      # values never in repr


def test_config_rejects_a_non_string_dsn(tmp_path):
    with pytest.raises(config_mod.ConfigError):
        config_mod.Config({"backend": "postgres", "dsn": 5}, tmp_path)


# ------------------------------------------------------ schema parity (no server)
def _sqlite_tables():
    conn = sqlite3.connect(":memory:")
    conn.executescript(schema.SCHEMA + projector_ddl.SQLITE)
    out = {}
    for (name,) in conn.execute("SELECT name FROM sqlite_master WHERE type='table'"
                                " AND name NOT LIKE 'sqlite_%'"):
        out[name] = [(r[1], r[3]) for r in conn.execute(f"PRAGMA table_info({name})")]
    idx = {r[0] for r in conn.execute("SELECT name, tbl_name FROM sqlite_master WHERE type='index'"
                                      " AND name NOT LIKE 'sqlite_%'")}
    trg = {r[0] for r in conn.execute("SELECT name, tbl_name FROM sqlite_master WHERE type='trigger'")}
    return out, idx, trg


def _all_pg_ddl():
    return "\n".join(m.sql for m in schema_pg.MIGRATIONS)


def test_pg_ddl_has_the_same_tables_columns_indexes_and_triggers():
    tables, indexes, triggers = _sqlite_tables()
    ddl = _all_pg_ddl()
    pg_tables = schema_pg.parse_tables(ddl)
    for name, cols in tables.items():
        assert name in pg_tables, name
        # These columns were appended in later Postgres migrations.
        floating = {"exec_workflow_id", "exec_run_id", "exec_attempt",
                    "exec_principal", "exec_retired_runs", "design_ref"} if name == "items" else set()
        assert [c for c, _ in cols if c not in floating] == [
            c for c, _ in pg_tables[name] if c not in floating], name
        assert dict(cols) == dict(pg_tables[name]), name
        assert [c for c, _ in cols if c in floating] == [
            c for c, _ in pg_tables[name] if c in floating], name
    assert set(pg_tables) == set(tables) | set(schema_pg_spawner.TABLES) | set(store_host_samples.TABLES)
    for name in indexes:
        assert re.search(rf"\b{name}\b", ddl), f"missing index {name}"
    for name in triggers:
        assert re.search(rf"CREATE TRIGGER {name}\b", ddl), f"missing trigger {name}"


def test_migrations_are_versioned_contiguously():
    versions = [m.version for m in schema_pg.MIGRATIONS]
    assert versions == list(range(1, len(versions) + 1))
    assert schema_pg.LATEST == versions[-1]


def test_exec_columns_are_only_added_by_migration_7():
    # sq5: the owner principal (fix 1) and the retired-run fence (fix 2) land in
    # the SAME Postgres migration 7 as the exec triple -- never in a shipped one.
    columns = {"exec_workflow_id", "exec_run_id", "exec_attempt",
               "exec_principal", "exec_retired_runs"}
    for migration in schema_pg.MIGRATIONS[:6]:
        assert not any(column in migration.sql for column in columns)
    migration = schema_pg.MIGRATIONS[6]
    assert migration.version == 7
    for column in columns:
        assert f"ALTER TABLE items ADD COLUMN IF NOT EXISTS {column} " in migration.sql


def test_changelog_migration_numbering_is_postgres_7():
    """V3-1 (haiku): the notes operators migrate from must name Postgres migration 7.

    The exec columns live in migration 7 (migration 6 shipped the JEV shadow), so
    no line may send an operator at migration 6 for them, and the new owner
    principal + retired-run fence columns need their own "Migration 7" section.
    """
    text = (Path(__file__).resolve().parents[1] / "CHANGELOG.md").read_text(
        encoding="utf-8")
    for line in text.splitlines():
        lowered = line.lower()
        if "migration 6" in lowered:
            assert not ("exec" in lowered and "migration 7" not in lowered), line
    assert "Migration 7" in text, "CHANGELOG needs a Migration 7 section"
    assert "exec_principal" in text and "exec_retired_runs" in text


def test_design3_tables_are_in_both_schemas():
    tables, _, triggers = _sqlite_tables()
    new = {"cards", "attempts", "decisions", "questions", "answers", "budget"}
    assert new <= set(tables)
    assert new <= set(schema_pg.parse_tables(schema_pg.MIGRATIONS[1].sql))
    assert not new & set(schema_pg.parse_tables(schema_pg.MIGRATIONS[0].sql))
    for table in ("attempts", "decisions", "answers"):
        for verb in ("update", "delete"):
            assert f"trg_{table}_append_only_{verb}" in triggers


def test_metrics_table_is_in_both_schemas():
    tables, _, _ = _sqlite_tables()
    assert "metrics" in tables
    mig = schema_pg.MIGRATIONS[3]
    assert mig.version == 4
    assert "metrics" in schema_pg.parse_tables(mig.sql)
    for earlier in schema_pg.MIGRATIONS[:3]:
        assert "metrics" not in schema_pg.parse_tables(earlier.sql)


def test_jev_shadow_table_is_in_both_schemas():
    tables, _, _ = _sqlite_tables()
    assert "jev_shadow" in tables
    mig = schema_pg.MIGRATIONS[5]
    assert mig.version == 6
    assert "jev_shadow" in schema_pg.parse_tables(mig.sql)
    for earlier in schema_pg.MIGRATIONS[:5]:
        assert "jev_shadow" not in schema_pg.parse_tables(earlier.sql)
    for value in schema.JEV_KINDS + schema.JEV_STATUSES:
        assert f"'{value}'" in mig.sql and f"'{value}'" in schema.JEV_DDL


def test_pg_exit_and_window_checks_match_sqlite():
    sql = schema_pg.MIGRATIONS[1].sql
    for value in schema.EXIT_CLASSES + schema.WINDOW_CLASSES:
        assert f"'{value}'" in sql and f"'{value}'" in schema.DESIGN3_DDL


def test_pg_text_columns_use_binary_collation():
    ddl = _all_pg_ddl()
    for name, body in schema_pg.table_bodies(ddl).items():
        for line in body.splitlines():
            if re.match(r"\s+\w+\s+TEXT\b", line):
                assert 'COLLATE "C"' in line, (name, line)


# ------------------------------------------------- portable-SQL guards (no server)
def _store_sources():
    from pathlib import Path
    root = Path(config_mod.__file__).parent
    names = [p for p in root.glob("*.py")
             if p.name not in ("db.py", "db_pg.py", "db_errors.py", "schema.py", "schema_pg.py",
                               "schema_guards.py", "importer.py", "copy_to_pg.py")]   # SQLite DDL / reader
    return {p.name: p.read_text() for p in names}


@pytest.mark.parametrize("needle", ["lastrowid", "INSERT OR ", "except sqlite3.", "sqlite3.Row"])
def test_store_sql_is_portable(needle):
    hits = [n for n, text in _store_sources().items() if needle in text]
    assert hits == [], f"{needle!r} is SQLite-only; use the db_errors tuples / portable SQL: {hits}"


def test_admin_migrate_on_sqlite(tmp_path, monkeypatch, capsys):
    import json
    monkeypatch.delenv("PG_KEEPER_BACKEND", raising=False)
    from plangraph.keeper import cli
    cfg = tmp_path / "keeper.json"
    cfg.write_text(json.dumps({"db": str(tmp_path / "k.db")}))
    cfg.chmod(0o600)
    assert cli.main(["--config", str(cfg), "admin", "init"]) == 0
    assert cli.main(["--config", str(cfg), "admin", "migrate"]) == 0
    assert "schema up to date" in capsys.readouterr().out


def test_admin_migrate_uses_private_dsn_and_check_schema_uses_runtime_dsn(tmp_path, monkeypatch, capsys):
    from types import SimpleNamespace
    from plangraph.keeper import cli

    cfg = tmp_path / "keeper.json"
    cfg.write_text('{"backend":"postgres","dsn":"runtime","pg_schema":"keeper"}')
    cfg.chmod(0o600)
    dsn = tmp_path / "migration.dsn"
    dsn.write_text("migration\n")
    dsn.chmod(0o644)
    opened = []

    class Connection:
        def close(self):
            pass

    def open_db(path, **kwargs):
        opened.append(kwargs)
        return Connection()

    monkeypatch.setattr(kdb, "open_db", open_db)
    monkeypatch.setattr(db_pg, "_psycopg", lambda: SimpleNamespace(
        conninfo=SimpleNamespace(conninfo_to_dict=lambda value: {"dbname": value}),
    ))
    admin = ["--config", str(cfg), "admin"]
    migrate = [*admin, "migrate", "--dsn-file", str(dsn)]
    assert cli.main(migrate) == 2
    assert not opened
    assert "mode 0600" in capsys.readouterr().err
    dsn.chmod(0o600)
    assert cli.main(migrate) == 0
    assert cli.main([*admin, "check-schema"]) == 0
    assert opened == [
        {"create": True, "backend": "postgres", "dsn": "migration", "schema": "keeper"},
        {"create": False, "backend": "postgres", "dsn": "runtime", "schema": "keeper"},
    ]


@pytest.mark.parametrize(("contents", "expected"), [
    ("dbname=keeper user=migrator\n", "dbname=keeper user=migrator"),
    ("PG_DSN=dbname=keeper user=migrator\n", "dbname=keeper user=migrator"),
    ("PG_DSN=\"dbname=keeper user=migrator\"\n", "dbname=keeper user=migrator"),
    ("PG_DSN='postgresql:///keeper'\n", "postgresql:///keeper"),
    ("PG_DSN=postgresql:///keeper\n\n", None),
    ("PG_DSN=postgresql:///keeper\nOTHER=fixture\n", None),
    ("OTHER=postgresql:///keeper\n", None),
    ("PG_DSN=\"postgresql:///keeper\n", None),
    ("PG_DSN=\n", None),
    ("not a DSN\n", None),
])
def test_migration_dsn_formats(contents, expected, tmp_path, monkeypatch, capsys):
    pytest.importorskip("psycopg")
    from plangraph.keeper import cli

    cfg = tmp_path / "keeper.json"
    cfg.write_text('{"backend":"postgres","dsn":"runtime","pg_schema":"keeper"}')
    cfg.chmod(0o600)
    dsn = tmp_path / "migration.dsn"
    dsn.write_text(contents)
    dsn.chmod(0o600)
    opened = []

    def open_db(_path, **kwargs):
        opened.append(kwargs["dsn"])
        return type("Connection", (), {"close": lambda self: None})()

    monkeypatch.setattr(kdb, "open_db", open_db)
    migrate = ["--config", str(cfg), "admin", "migrate", "--dsn-file", str(dsn)]
    if expected is None:
        assert cli.main(migrate) == 2
        assert not opened
        assert capsys.readouterr().err == (
            "admin: migration DSN file: expected a DSN or one PG_DSN= line\n"
        )
    else:
        assert cli.main([*migrate, "--dry-run"]) == 0
        assert not opened
        assert cli.main(migrate) == 0
        assert opened == [expected]


def test_migrate_existing_schema_does_not_require_database_create():
    class SchemaOwner:
        def execute(self, sql, params=()):
            assert not sql.startswith("CREATE SCHEMA"), "schema owner has no database CREATE permission"
            if "FROM pg_catalog.pg_namespace" in sql:
                assert params == ("keeper",)
                return self
            if sql == "SELECT version FROM schema_migrations":
                return [(step.version,) for step in schema_pg.MIGRATIONS]

        def fetchone(self):
            return (True,)

    assert db_pg.migrate(SchemaOwner(), "keeper") == []


class _FakeRaw:
    """Just enough of a psycopg connection to drive PgConnection's transaction control."""

    def __init__(self, status):
        self.sent = []
        self.info = type("Info", (), {"transaction_status": status})()

    def execute(self, sql, params=None):
        self.sent.append(sql)


def test_commit_and_rollback_only_when_a_transaction_is_open():
    idle = db_pg.PgConnection(_FakeRaw(0), "k_x")
    idle.commit()
    idle.rollback()
    assert idle._raw.sent == []
    busy = db_pg.PgConnection(_FakeRaw(2), "k_x")
    busy.commit()
    busy.rollback()
    assert busy._raw.sent == ["COMMIT", "ROLLBACK"]


@pytest.mark.parametrize("mutation", ["reorder", "floating_reorder", "missing", "extra"])
def test_parity_rejects_column_drift(monkeypatch, mutation):
    original = schema_pg.parse_tables

    def changed(ddl):
        tables = original(ddl)
        cols = tables["items"]
        if mutation == "reorder":
            cols[0], cols[1] = cols[1], cols[0]
        elif mutation == "floating_reorder":
            a, b = [i for i, (c, _) in enumerate(cols)
                    if c in ("exec_workflow_id", "exec_run_id")]
            cols[a], cols[b] = cols[b], cols[a]
        elif mutation == "missing":
            cols.pop(0)
        else:
            cols.append(("unexpected_column", 0))
        return tables

    monkeypatch.setattr(schema_pg, "parse_tables", changed)
    with pytest.raises(AssertionError):
        test_pg_ddl_has_the_same_tables_columns_indexes_and_triggers()


# --------------------------------------------------------------- lock_pg / keepalives
def test_keeper_connection_options_carry_keepalives(tmp_path, monkeypatch):
    from types import SimpleNamespace

    calls = []

    class FakeRaw:
        def execute(self, sql, params=()):
            return SimpleNamespace(fetchone=lambda: (True,))

        def close(self):
            pass

    def fake_connect(dsn, **kwargs):
        calls.append((dsn, kwargs))
        return FakeRaw()

    monkeypatch.setattr(db_pg, "_psycopg", lambda: SimpleNamespace(
        connect=fake_connect, Error=RuntimeError))
    lock = db_pg.lock_pg(tmp_path / "k.db", dsn="postgresql://192.0.2.1/db", schema="keeper")
    lock.release()
    assert len(calls) == 1
    _dsn, kwargs = calls[0]
    assert kwargs["keepalives"] == 1
    idle, interval, count = (
        kwargs["keepalives_idle"], kwargs["keepalives_interval"], kwargs["keepalives_count"])
    assert idle > 0 and interval > 0 and count > 0
    assert idle + interval * count <= 60


def test_boot_tag_changes_with_the_boot_id_and_fails_closed(tmp_path):
    boot = tmp_path / "boot_id"
    boot.write_text("aaaa-1\n", encoding="utf-8")
    first = db_pg._boot_tag(boot)
    boot.write_text("bbbb-2\n", encoding="utf-8")
    assert first and db_pg._boot_tag(boot) not in (None, first)
    boot.write_bytes(b"\xff\xfe")
    assert db_pg._boot_tag(boot) is None
    assert db_pg._boot_tag(tmp_path / "missing") is None


def test_an_undecodable_machine_id_fails_closed_instead_of_raising(tmp_path, monkeypatch):
    bad = tmp_path / "machine-id"
    bad.write_bytes(b"\xff\xfe\x00")
    assert db_pg._read_id(bad) is None
    real = db_pg.Path
    monkeypatch.setattr(db_pg, "Path", lambda p: real(bad) if str(p).endswith("machine-id") else real(p))
    monkeypatch.setattr(db_pg.socket, "gethostname", lambda: "shared-name")
    assert db_pg._host_tag() is None          # no raise; a hostname alone never names a host
    assert isinstance(db_pg._application_name(), (str, type(None)))


def test_application_name_carries_host_tag_and_keeps_pgappname(monkeypatch):
    monkeypatch.delenv("PGAPPNAME", raising=False)
    monkeypatch.setattr(db_pg, "_boot_tag", lambda *a: "b00000000001")
    tag = db_pg._host_tag() + ".b00000000001"
    assert db_pg._application_name() == tag
    monkeypatch.setenv("PGAPPNAME", "svc")
    assert db_pg._application_name() == f"{tag} svc"


def test_connect_sets_the_host_tag_as_application_name(monkeypatch):
    from types import SimpleNamespace
    seen = {}

    def fake_connect(dsn, **kw):
        seen.update(kw)
        return SimpleNamespace(execute=lambda *a, **k: None, close=lambda: None)

    monkeypatch.setattr(db_pg, "_psycopg", lambda: SimpleNamespace(connect=fake_connect, Error=RuntimeError))
    monkeypatch.delenv("PGAPPNAME", raising=False)
    db_pg._connect("postgresql://192.0.2.1/db", 5000)
    assert seen["application_name"].startswith(db_pg._host_tag())


def test_local_ip_reads_socket_without_closing_it():
    import ipaddress
    import socket

    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.bind(("127.0.0.1", 0))
    srv.listen(1)
    client = socket.create_connection(srv.getsockname())
    accepted, _ = srv.accept()
    try:
        raw = type("SockRaw", (), {"fileno": lambda self: client.fileno()})()
        assert db_pg._local_ip(raw) == ipaddress.ip_address("127.0.0.1")
        assert client.getsockname()[0] == "127.0.0.1"
    finally:
        client.close()
        accepted.close()
        srv.close()


class _FakeLockRaw:
    def __init__(self, try_results, holders, fail_on=None):
        self._try_results = list(try_results)
        self._holders = list(holders)
        self.fail_on = fail_on
        self.terminated = []
        self.closed = False

    def fileno(self):
        return -1

    def execute(self, sql, params=()):
        if self.fail_on and self.fail_on in sql:
            raise RuntimeError("probe failed")
        if "pg_try_advisory_lock" in sql:
            got = self._try_results.pop(0) if self._try_results else False
            return type("R", (), {"fetchone": lambda _s: (got,)})()
        if "pg_locks" in sql:
            holders = list(self._holders)
            return type("R", (), {"fetchall": lambda _s: holders})()
        if "pg_terminate_backend" in sql:
            self.terminated.append(params[0])
            return type("R", (), {"fetchone": lambda _s: (True,)})()
        return type("R", (), {"fetchone": lambda _s: None})()

    def close(self):
        self.closed = True


def _patch_lock(monkeypatch, raw, *, boot="b00000000001", local="192.0.2.10", tag="pgk-aaaaaaaaaaaa"):
    import ipaddress
    from types import SimpleNamespace

    monkeypatch.setattr(db_pg, "_psycopg", lambda: SimpleNamespace(
        connect=lambda dsn, **kw: raw, Error=RuntimeError))
    monkeypatch.setattr(db_pg, "_boot_tag", lambda *a: boot)
    monkeypatch.setattr(db_pg, "_host_tag", lambda: tag)
    monkeypatch.setattr(db_pg, "_local_ip", lambda r: ipaddress.ip_address(local) if local else None)


TAG = "pgk-aaaaaaaaaaaa"
OLD = TAG + ".b00000000000"      # this host, an earlier boot
NOW = TAG + ".b00000000001"      # this host, this boot


def test_lock_pg_terminates_stale_preboot_holder_from_this_host_once(tmp_path, monkeypatch, capsys):
    raw = _FakeLockRaw([False, True], [(66755, "192.0.2.10", OLD)])
    _patch_lock(monkeypatch, raw)

    lock = db_pg.lock_pg(tmp_path / "k.db", dsn="postgresql://192.0.2.1/db", schema="keeper")
    try:
        assert raw.terminated == [66755]
        assert not raw.closed
        err = capsys.readouterr().err.strip().splitlines()
        assert len(err) == 1
        assert "66755" in err[0] and "keeper" in err[0]
        assert "192.0.2.10" not in err[0]
    finally:
        lock.release()
    assert raw.closed


@pytest.mark.parametrize(("holders", "boot", "local"), [
    # a holder of this boot is never stale, however old (no clock is compared)
    ([(66755, "192.0.2.10", NOW)], "b00000000001", "192.0.2.10"),
    # same egress address, other host (other tag, no tag, host-only tag, tag as a mere substring)
    ([(66755, "192.0.2.10", "pgk-bbbbbbbbbbbb.b00000000000")], "b00000000001", "192.0.2.10"),
    ([(66755, "192.0.2.10", "")], "b00000000001", "192.0.2.10"),
    ([(66755, "192.0.2.10", None)], "b00000000001", "192.0.2.10"),
    ([(66755, "192.0.2.10", TAG)], "b00000000001", "192.0.2.10"),            # no boot tag: unprovable
    ([(66755, "192.0.2.10", "x" + OLD)], "b00000000001", "192.0.2.10"),
    ([(66755, "192.0.2.10", OLD[:-4])], "b00000000001", "192.0.2.10"),        # truncated boot tag
    ([(66755, "192.0.2.10", NOW[:-3])], "b00000000001", "192.0.2.10"),        # same boot, cut by PostgreSQL
    ([(66755, "192.0.2.10", "svc " + OLD)], "b00000000001", "192.0.2.10"),    # the tag must lead
    ([(66755, "192.0.2.10", TAG + ".")], "b00000000001", "192.0.2.10"),
    ([(66755, "192.0.2.99", OLD)], "b00000000001", "192.0.2.10"),            # other address
    ([(66755, "192.0.2.10", OLD)], None, "192.0.2.10"),                      # this boot unknown
    ([(66755, "192.0.2.10", OLD)], "b00000000001", None),
])
def test_lock_pg_never_terminates_a_holder_of_this_boot_or_another_host(
        tmp_path, monkeypatch, holders, boot, local):
    raw = _FakeLockRaw([False], holders)
    _patch_lock(monkeypatch, raw, boot=boot, local=local)

    with pytest.raises(db_pg.KeeperLocked, match="postgres schema keeper"):
        db_pg.lock_pg(tmp_path / "k.db", dsn="postgresql://192.0.2.1/db", schema="keeper")
    assert raw.terminated == []
    assert raw.closed


def test_a_holder_from_just_before_the_reboot_is_terminated(tmp_path, monkeypatch):
    """A holder that ran only seconds before the reboot is still from an earlier boot (no age margin)."""
    raw = _FakeLockRaw([False, True], [(7, "192.0.2.10", OLD)])
    _patch_lock(monkeypatch, raw)
    db_pg.lock_pg(tmp_path / "k.db", dsn="postgresql://192.0.2.1/db", schema="keeper").release()
    assert raw.terminated == [7]


def test_holder_tag_may_precede_a_pgappname(tmp_path, monkeypatch):
    raw = _FakeLockRaw([False, True], [(7, "192.0.2.10", f"{OLD} svc")])
    _patch_lock(monkeypatch, raw)
    db_pg.lock_pg(tmp_path / "k.db", dsn="postgresql://192.0.2.1/db", schema="keeper").release()
    assert raw.terminated == [7]


def test_a_host_that_cannot_name_itself_terminates_nothing(tmp_path, monkeypatch):
    raw = _FakeLockRaw([False], [(7, "192.0.2.10", OLD)])
    _patch_lock(monkeypatch, raw)
    monkeypatch.setattr(db_pg, "_host_tag", lambda: None)
    with pytest.raises(db_pg.KeeperLocked):
        db_pg.lock_pg(tmp_path / "k.db", dsn="postgresql://192.0.2.1/db", schema="keeper")
    assert raw.terminated == []


@pytest.mark.parametrize("fail_on", ["pg_locks", "pg_terminate_backend"])
def test_a_failing_cleanup_probe_is_a_refusal_not_a_crash(tmp_path, monkeypatch, fail_on):
    raw = _FakeLockRaw([False, False], [(7, "192.0.2.10", OLD)], fail_on=fail_on)
    _patch_lock(monkeypatch, raw)
    with pytest.raises(db_pg.KeeperLocked, match="postgres schema keeper"):
        db_pg.lock_pg(tmp_path / "k.db", dsn="postgresql://192.0.2.1/db", schema="keeper")
    assert raw.terminated == []


def test_a_failing_cleanup_probe_does_not_break_a_blocking_wait(tmp_path, monkeypatch):
    raw = _FakeLockRaw([False], [], fail_on="pg_locks")
    _patch_lock(monkeypatch, raw)
    lock = db_pg.lock_pg(tmp_path / "k.db", blocking=True, dsn="postgresql://192.0.2.1/db", schema="keeper")
    lock.release()


def test_a_failed_termination_is_not_logged_as_one(tmp_path, monkeypatch, capsys):
    raw = _FakeLockRaw([False], [(7, "192.0.2.10", OLD)])
    _patch_lock(monkeypatch, raw)
    monkeypatch.setattr(raw, "execute", lambda sql, params=(), _o=raw.execute:
                        type("R", (), {"fetchone": lambda _s: (False,)})()
                        if "pg_terminate_backend" in sql else _o(sql, params))
    with pytest.raises(db_pg.KeeperLocked):
        db_pg.lock_pg(tmp_path / "k.db", dsn="postgresql://192.0.2.1/db", schema="keeper")
    assert "terminated" not in capsys.readouterr().err


def test_a_holder_that_vanished_is_retried_once_without_termination(tmp_path, monkeypatch):
    raw = _FakeLockRaw([False, True], [])
    _patch_lock(monkeypatch, raw)
    db_pg.lock_pg(tmp_path / "k.db", dsn="postgresql://192.0.2.1/db", schema="keeper").release()
    assert raw.terminated == []


def test_a_long_pgappname_cannot_truncate_the_tag(monkeypatch):
    monkeypatch.setenv("PGAPPNAME", "x" * 200)
    monkeypatch.setattr(db_pg, "_boot_tag", lambda *a: "b00000000001")
    assert db_pg._application_name()[:63].startswith(db_pg._host_tag() + ".b00000000001 ")
