"""Open PostgreSQL connections and advisory locks for the keeper."""
from __future__ import annotations

import os
from contextlib import contextmanager

from . import db_pg
from .db_pg import PgKeeperLock as KeeperLock

__all__ = ["open_db", "lock_keeper", "KeeperLock", "select_backend"]


def select_backend(explicit=None) -> str:
    """Accept current connection settings and refuse the retired backend."""
    choice = explicit if explicit is not None else (os.environ.get("PG_KEEPER_BACKEND") or "postgres")
    if choice != "postgres":
        raise ValueError(f"unknown keeper backend {choice!r}; PostgreSQL is required")
    return choice


def _pg_dsn(dsn):
    return dsn or os.environ.get("PG_DSN")


def _pg_schema(schema):
    return schema or os.environ.get("PG_SCHEMA") or None


def open_db(path, *, create: bool = False, busy_timeout: int = 5000,
            backend=None, dsn=None, schema=None):
    """Open the configured keeper schema, migrating it only on an explicit create."""
    select_backend(backend)
    return db_pg.open_pg(path, create=create, busy_timeout=busy_timeout,
                         dsn=_pg_dsn(dsn), schema=_pg_schema(schema))


@contextmanager
def read_transaction(path, *, schema=None, dsn=None):
    """Open an independent read-only transaction for a committed snapshot."""
    with db_pg.read_transaction(_pg_schema(schema) or db_pg.derive_schema(path), _pg_dsn(dsn)) as conn:
        yield conn


def lock_keeper(path, *, blocking: bool = False, backend=None, dsn=None, schema=None):
    """Take the keeper's session advisory lock on a dedicated connection."""
    select_backend(backend)
    return db_pg.lock_pg(path, blocking=blocking, dsn=_pg_dsn(dsn), schema=_pg_schema(schema))
