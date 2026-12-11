"""PostgreSQL exception groups shared by the keeper store and API."""
from __future__ import annotations

from .db_pg import DdlDenied

__all__ = ["INTEGRITY", "OPERATIONAL", "PROGRAMMING", "NO_TABLE", "DENIED",
           "have_psycopg"]

INTEGRITY: tuple = ()
#: busy / lock-timeout style failures: a lost race, not a crash.
OPERATIONAL: tuple = ()
#: a request the database could not even bind or store (wrong type, NUL, overflow).
PROGRAMMING: tuple = ()
NO_TABLE: tuple = ()
DENIED: tuple = (DdlDenied,)

try:                                          # pragma: no cover - depends on the env
    import psycopg
    from psycopg import errors as _pge
except ImportError:                           # pragma: no cover
    psycopg = None
else:
    INTEGRITY += (psycopg.IntegrityError,)
    OPERATIONAL += (psycopg.OperationalError,)
    # DataError: 22xxx (invalid text for an integer, NUL in text, out of range).
    PROGRAMMING += (psycopg.ProgrammingError, psycopg.DataError)
    NO_TABLE += (_pge.UndefinedTable,)


def have_psycopg() -> bool:
    return psycopg is not None
