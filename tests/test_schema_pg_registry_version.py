"""The shared AST reader for ``schema_pg.MIGRATIONS`` never disagrees with what the keeper loads."""
import pytest

from plangraph.keeper import schema_pg


REAL = "MIGRATIONS = (Migration(1, 'a', X), Migration(2, 'b', Y))\n"


def _runtime_latest(source):
    ns = {"Migration": lambda version, name, sql: type("M", (), {"version": version})(),
          "X": "sql", "Y": "sql", "Z": "sql"}
    exec(compile(source, "<fixture>", "exec"), ns)
    return ns["MIGRATIONS"][-1].version


@pytest.mark.parametrize("source", [
    "MIGRATIONS = (Migration(1, 'a', X),)\n",
    REAL,
    "\"\"\"Doc:\nMIGRATIONS = (Migration(1, 'a', X),)\n\"\"\"\n" + REAL,
    "MIGRATIONS=(Migration(1,'a',X),\n Migration(2,'b',Y))\n",
    # Every mutating/rebinding form must be refused, never silently report a stale version.
    "MIGRATIONS = [Migration(1, 'a', X)]\n",
    "MIGRATIONS = [Migration(1, 'a', X)]\nMIGRATIONS.append(Migration(2, 'b', Y))\n",
    "MIGRATIONS = [Migration(1, 'a', X)]\nMIGRATIONS.extend([Migration(2, 'b', Y)])\n",
    "MIGRATIONS = [Migration(1, 'a', X)]\nMIGRATIONS[:] = [Migration(1, 'a', X), Migration(2, 'b', Y)]\n",
    REAL + "MIGRATIONS += (Migration(3, 'c', Z),)\n",
    REAL + "MIGRATIONS: tuple = (Migration(1, 'a', X), Migration(2, 'b', Y), Migration(3, 'c', Z))\n",
    "if False: MIGRATIONS = (Migration(1, 'a', X),)\n" + REAL,
    "def f():\n    global MIGRATIONS\n    MIGRATIONS = (Migration(1, 'a', X),)\n" + REAL,
    "from other import MIGRATIONS\n" + REAL,
    "MIGRATIONS = (Migration(1, 'a', X),)\n"
    "match (Migration(1, 'a', X), Migration(2, 'b', Y)):\n    case MIGRATIONS:\n        pass\n",
    "MIGRATIONS = (Migration(1, 'a', X),)\n"
    "match [Migration(1, 'a', X), Migration(2, 'b', Y)]:\n    case [*MIGRATIONS]:\n        pass\n",
    "MIGRATIONS = (Migration(1, 'a', X),)\n"
    "match {'k': 1}:\n    case {**MIGRATIONS}:\n        pass\n",
    "MIGRATIONS = (Migration(1, 'a', X),)\n"
    "match 1:\n    case 1 as MIGRATIONS:\n        pass\n",
])
def test_the_reader_never_reports_a_version_other_than_the_one_the_keeper_loads(source):
    """Every shape either raises or agrees with runtime ``LATEST``: no write hides a schema rise."""
    try:
        reported = schema_pg.registry_version(source)
    except ValueError:
        return
    assert reported == _runtime_latest(source)


def test_real_schema_pg_matches_runtime_latest():
    from pathlib import Path
    text = Path(schema_pg.__file__).read_text(encoding="utf-8")
    assert schema_pg.registry_version(text) == schema_pg.LATEST
