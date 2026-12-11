"""PostgreSQL keeper migration coverage that survives the SQLite copy tool."""
import os

import pytest

from plangraph.keeper import db as kdb

DSN = os.environ.get("PG_DSN")
needs_pg = pytest.mark.skipif(not DSN, reason="PG_DSN not set (Postgres service container)")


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
