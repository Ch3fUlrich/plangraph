"""The shared AST reader for ``schema_pg.MIGRATIONS`` never disagrees with what the keeper loads."""
import pytest

from plangraph.keeper import schema_pg


CLS = "from dataclasses import dataclass\n@dataclass(frozen=True)\nclass Migration:\n    version: int\n    name: str\n    sql: str\n"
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


@pytest.mark.parametrize("source", [
    REAL + "exec(\"MIGRATIONS = (Migration(1,'a',X), Migration(2,'b',Y), Migration(3,'c',Z))\")\n",
    REAL + "globals()['MIGRATIONS'] = (Migration(1,'a',X), Migration(2,'b',Y), Migration(3,'c',Z))\n",
    REAL + "vars()['MIGRATIONS'] = ()\n",
    REAL + "setattr(__import__('sys').modules[__name__], 'MIGRATIONS', ())\n",
    REAL + "import sys\nsys.modules[__name__].MIGRATIONS = ()\n",
    REAL + "__builtins__.exec('MIGRATIONS = ()')\n",
    REAL + "from other import *\n",
    REAL + "import builtins\nbuiltins.exec(\"MIGRATIONS = (Migration(1,'a',X), Migration(2,'b',Y), Migration(3,'c',Z))\")\n",
    REAL + "import builtins as b\nb.exec('MIGRATIONS = ()')\n",
    REAL + "from builtins import exec as run\nrun('MIGRATIONS = ()')\n",
    REAL + "import sys\ngetattr(sys, 'modules')[__name__].MIGRATIONS = ()\n",
    REAL + "import importlib\nimportlib.import_module(__name__).MIGRATIONS = ()\n",
    REAL + "object.__setattr__(MIGRATIONS[-1], 'version', 99)\n",
    REAL + "Migration.version = property(lambda self: 99)\n",
    REAL + "MIGRATIONS[-1].version = 99\n",
    REAL + "import pickle\npickle.loads(b'')\n",
    REAL + "from . import _evil\n",
    REAL + "from ._evil import *\n",
    REAL + "from ._evil import thing\n",
    REAL + "from .schema import *\n",
    REAL + "from ..schema import PG\n",
    REAL + "from .schema_pg import X\n",
    CLS.replace("version: int\n    name: str", "name: str\n    version: int") + REAL,
    CLS.replace("import dataclass", "import dataclass as d") + REAL,
    "from dataclasses import dataclass\ndataclass = lambda **kw: (lambda c: property(lambda self: 99))\n" + CLS + REAL,
    CLS.replace("@dataclass(frozen=True)", "@dataclass(frozen=True)\n@other") + REAL,
    CLS.replace("class Migration:", "class Migration(tuple):") + REAL,
    REAL + "if True:\n    pass\n",
    REAL + "def evil(x):\n    global MIGRATIONS\n    MIGRATIONS = ()\n    return x\nY = frozenset(Migration(1) for Migration in (evil,))\n",
    REAL + "Y = frozenset(_in(1) for _in in (evil,))\n",
    REAL + "Y = (frozenset(1) for a, frozenset in ())\n",
    REAL + "def frozenset(x):\n    return x\n",
    REAL + "frozenset = evil\n",
    REAL + "from .other import evil as frozenset\n",
    REAL + "def _in(values):\n    MIGRATIONS = ()\n",
    REAL + "_in = evil\n",
    REAL + "from .other import evil as _in\n",
    REAL + "def f(x: evil()):\n    pass\n",
    REAL + "def f(x) -> evil():\n    pass\n",
    REAL + "def f(*a: evil(), **k: evil()):\n    pass\n",
    REAL + "def f(*, x: evil()):\n    pass\n",
    REAL + "X = [].append(1)\n",
    REAL + "X = evil()\n",
    REAL + "MIGRATIONS += (Migration(3, 'c', Z),)\n",
    REAL + "for MIGRATIONS in ():\n    pass\n",
    REAL + "@decorate\ndef f():\n    pass\n",
    REAL + "import marshal\n",
    CLS.replace("@dataclass(frozen=True)", "@dataclass") + REAL,
    CLS.replace("sql: str", "sql: str\n    def __post_init__(self):\n        pass") + REAL,
    CLS.replace("sql: str", "sql: str\n    @property\n    def version(self):\n        return 99") + REAL,
    REAL + "def _f():\n    pass\n_f.__globals__['MIGRATIONS'] = ()\n",
    REAL + "(lambda: 0).__globals__['MIGRATIONS'] = (Migration(1, 'a', X), Migration(2, 'b', Y), Migration(3, 'c', Z))\n",
    "Migration = lambda v, n, s: v + 5\nMIGRATIONS = (Migration(1, 'a', X), Migration(2, 'b', Y))\n",
    "class Migration:\n    pass\n" + REAL + "class Migration:\n    pass\n",
    "def Migration(v, n, s):\n    return v\n" + REAL + "Migration = lambda v, n, s: v + 5\n",
])
def test_dynamic_rebinding_and_migration_redefinition_are_refused(source):
    """The reader must refuse, not report the literal version, when the module can rebind the registry."""
    with pytest.raises(ValueError):
        schema_pg.registry_version(source)


def test_the_exec_rebinding_really_changes_the_runtime_version():
    """Why the refusal above matters: runtime LATEST is higher than the literal registry."""
    source = REAL + "exec(\"MIGRATIONS = (Migration(1,'a',X), Migration(2,'b',Y), Migration(3,'c',Z))\")\n"
    assert _runtime_latest(source) == 3


def test_the_plain_frozen_dataclass_shape_is_accepted():
    assert schema_pg.registry_version(CLS + REAL) == 2


def test_a_named_ddl_provider_import_is_accepted():
    assert schema_pg.registry_version("from .schema import INCIDENTS_DDL as D\n" + REAL) == 2
