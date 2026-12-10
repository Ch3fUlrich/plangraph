"""Keeper Postgres schema: versioned migrations, same logical schema as SQLite.

Migration 1 is the logical equivalent of SQLite schema v9 (``schema.py``): the same
tables with the same columns in the same order, the same indexes and the same
locking triggers (plpgsql functions + row triggers, ``ERRCODE 23000`` so the store
sees an integrity error exactly as it does for SQLite ``RAISE(ABORT)``).

Dialect choices: every TEXT column is ``COLLATE "C"`` (SQLite BINARY ordering, so
``ORDER BY key`` is identical); JSON columns stay TEXT (the event hash is computed
in Python over canonical JSON); ``events.seq`` and ``run_tokens.id`` carry no
sequence (the store assigns them, so a rolled-back write never leaves a gap).

Migration 2 adds the design-3 tables (cards, attempts, decisions, questions, answers,
budget) and the append-only triggers on attempts, decisions and answers.

A later change appends a new ``Migration`` to ``MIGRATIONS``; never edit one that
shipped.  ``db_pg.migrate`` applies the pending ones under an advisory lock.
"""
from __future__ import annotations

import ast
import re
from dataclasses import dataclass

from ..projector.ddl import PG as PROJECTOR_PG
from .schema import CLAIM_DEFINITION_INDEX_DDL, EVENT_AUDIENCE_DDL, EXIT_CLASSES, INCIDENTS_DDL, JEV_KINDS, JEV_STATUSES, LANDING_CLAIMS_DDL, LANDING_JOBS_DDL, LANDING_STAGE_CONSTRAINT, LANDING_STAGES_V18_DDL, LANDING_TRAINS_DDL, WINDOW_CLASSES
from .schema import CRITERIA_AMENDMENTS_TABLE
from .messages_schema import ACK_PG, PG as MESSAGES_DDL
from .schema_pg_spawner import PG as SPAWNER_DDL
from .schema_pg_baseline import BASELINE as _V1
from .placement_rules_schema import PG as PLACEMENT_RULES_DDL
__all__ = ["Migration", "MIGRATIONS", "LATEST", "parse_tables", "table_bodies",
           "registry_version", "BOOTSTRAP"]


@dataclass(frozen=True)
class Migration:
    version: int
    name: str
    sql: str


#: Created by the runner itself before any migration.
BOOTSTRAP = """
CREATE TABLE IF NOT EXISTS schema_migrations (
    version    INTEGER PRIMARY KEY,
    name       TEXT NOT NULL,
    applied_at TEXT NOT NULL
)
"""

# The reviewed/cancelled test shared by every locking trigger (see schema._LOCKED).

def _in(values):
    return ",".join(f"'{v}'" for v in values)


# Design-3 tables (SQLite schema v10, ``schema.DESIGN3_DDL``).  Same columns in the
# same order; INTEGER -> BIGINT, REAL -> DOUBLE PRECISION; ids are assigned by the
# store (MAX(id)+1 inside the write lock), like ``run_tokens``.
_V2 = f"""
CREATE TABLE cards (
    key             TEXT COLLATE "C" PRIMARY KEY REFERENCES items(key),
    outcome         TEXT COLLATE "C" NOT NULL,
    read_set        TEXT COLLATE "C" NOT NULL DEFAULT '[]',
    write_set       TEXT COLLATE "C" NOT NULL DEFAULT '[]',
    exports         TEXT COLLATE "C" NOT NULL DEFAULT '[]',
    forbid_paths    TEXT COLLATE "C" NOT NULL DEFAULT '[]',
    check_cmd       TEXT COLLATE "C",
    smoke_checks    TEXT COLLATE "C" NOT NULL DEFAULT '[]',
    heldout_check   TEXT COLLATE "C",
    check_kind     TEXT COLLATE "C" NOT NULL DEFAULT 'change',
    check_reads    TEXT COLLATE "C" NOT NULL DEFAULT '[]',
    window_class    TEXT COLLATE "C" CHECK (window_class IN ({_in(WINDOW_CLASSES)})),
    risk_tags       TEXT COLLATE "C" NOT NULL DEFAULT '[]',
    estimate_tokens BIGINT,
    updated_at      TEXT COLLATE "C"
);

CREATE TABLE attempts (
    id           BIGINT PRIMARY KEY,
    key          TEXT COLLATE "C" NOT NULL REFERENCES items(key),
    n            BIGINT NOT NULL,
    harness      TEXT COLLATE "C",
    model        TEXT COLLATE "C",
    combo        TEXT COLLATE "C",
    class        TEXT COLLATE "C",
    started_at   TEXT COLLATE "C",
    ended_at     TEXT COLLATE "C",
    exit_class   TEXT COLLATE "C" NOT NULL CHECK (exit_class IN ({_in(EXIT_CLASSES)})),
    tokens_in    BIGINT,
    tokens_out   BIGINT,
    cost         DOUBLE PRECISION,
    run_id       TEXT COLLATE "C",
    workflow_id  TEXT COLLATE "C",
    log_ref      TEXT COLLATE "C",
    UNIQUE (key, n)
);
CREATE INDEX idx_attempts_key ON attempts(key);

CREATE TABLE decisions (
    id      TEXT COLLATE "C" PRIMARY KEY,
    ts      TEXT COLLATE "C" NOT NULL,
    actor   TEXT COLLATE "C",
    kind    TEXT COLLATE "C" NOT NULL CHECK (kind IN ('operator','judge')),
    text    TEXT COLLATE "C" NOT NULL,
    closes  TEXT COLLATE "C" NOT NULL DEFAULT '[]',
    waives  TEXT COLLATE "C" NOT NULL DEFAULT '[]'
);

CREATE TABLE questions (
    id             BIGINT PRIMARY KEY,
    key            TEXT COLLATE "C" NOT NULL REFERENCES items(key),
    text           TEXT COLLATE "C" NOT NULL,
    default_answer TEXT COLLATE "C",
    deadline       TEXT COLLATE "C",
    risk_tags      TEXT COLLATE "C" NOT NULL DEFAULT '[]',
    state          TEXT COLLATE "C" NOT NULL DEFAULT 'open'
                   CHECK (state IN ('open','answered','timeout')),
    created_at     TEXT COLLATE "C" NOT NULL
);
CREATE INDEX idx_questions_key ON questions(key);

CREATE TABLE answers (
    question_id BIGINT PRIMARY KEY REFERENCES questions(id),
    ts          TEXT COLLATE "C" NOT NULL,
    actor       TEXT COLLATE "C",
    text        TEXT COLLATE "C" NOT NULL,
    source      TEXT COLLATE "C" NOT NULL CHECK (source IN ('answer','question_timeout'))
);

CREATE TABLE budget (
    provider TEXT COLLATE "C" NOT NULL,
    day      TEXT COLLATE "C" NOT NULL,
    tokens   BIGINT NOT NULL DEFAULT 0,
    cost     DOUBLE PRECISION NOT NULL DEFAULT 0,
    meter    DOUBLE PRECISION,
    PRIMARY KEY (provider, day)
);

-- attempts, decisions and answers are append-only.
CREATE TRIGGER trg_attempts_append_only_update BEFORE UPDATE ON attempts
    FOR EACH ROW EXECUTE FUNCTION pgk_reject('attempts are append-only');
CREATE TRIGGER trg_attempts_append_only_delete BEFORE DELETE ON attempts
    FOR EACH ROW EXECUTE FUNCTION pgk_reject('attempts are append-only');
CREATE TRIGGER trg_attempts_append_only_truncate BEFORE TRUNCATE ON attempts
    FOR EACH STATEMENT EXECUTE FUNCTION pgk_reject('attempts are append-only');
CREATE TRIGGER trg_decisions_append_only_update BEFORE UPDATE ON decisions
    FOR EACH ROW EXECUTE FUNCTION pgk_reject('decisions are append-only');
CREATE TRIGGER trg_decisions_append_only_delete BEFORE DELETE ON decisions
    FOR EACH ROW EXECUTE FUNCTION pgk_reject('decisions are append-only');
CREATE TRIGGER trg_decisions_append_only_truncate BEFORE TRUNCATE ON decisions
    FOR EACH STATEMENT EXECUTE FUNCTION pgk_reject('decisions are append-only');
CREATE TRIGGER trg_answers_append_only_update BEFORE UPDATE ON answers
    FOR EACH ROW EXECUTE FUNCTION pgk_reject('answers are append-only');
CREATE TRIGGER trg_answers_append_only_delete BEFORE DELETE ON answers
    FOR EACH ROW EXECUTE FUNCTION pgk_reject('answers are append-only');
CREATE TRIGGER trg_answers_append_only_truncate BEFORE TRUNCATE ON answers
    FOR EACH STATEMENT EXECUTE FUNCTION pgk_reject('answers are append-only');
"""

#: Logical twin of ``schema.METRICS_DDL`` (SQLite schema v11).
_V4 = """
CREATE TABLE metrics (
    day         TEXT COLLATE "C" NOT NULL,
    metric      TEXT COLLATE "C" NOT NULL,
    value       DOUBLE PRECISION NOT NULL,
    source      TEXT COLLATE "C" NOT NULL DEFAULT '',
    computed_at TEXT COLLATE "C" NOT NULL,
    PRIMARY KEY (day, metric)
);
"""

#: Logical twin of ``schema.LOCKS_DDL`` (SQLite schema v12).  ``repo`` carries no
#: NOT NULL: SQLite PRAGMA reports notnull=0 for a non-INTEGER TEXT PRIMARY KEY,
#: and the parity test compares against that.
_V5 = """
CREATE TABLE merge_locks (
    repo       TEXT COLLATE "C" PRIMARY KEY,
    token      BIGINT NOT NULL,
    owner      TEXT COLLATE "C" NOT NULL DEFAULT '',
    expires_at BIGINT NOT NULL DEFAULT 0
);
"""

#: Logical twin of ``schema.JEV_DDL`` (SQLite schema v13).  ``id BIGINT PRIMARY KEY``
#: is NOT NULL on both backends (unlike a TEXT primary key); ``key`` carries no
#: foreign key.  ``outcome`` is the one column filled in later, first write wins.
_V6 = f"""
CREATE TABLE jev_shadow (
    id                BIGINT PRIMARY KEY,
    key               TEXT COLLATE "C" NOT NULL,
    attempt           BIGINT,
    decision_id       TEXT COLLATE "C",
    input_hash        TEXT COLLATE "C",
    kind              TEXT COLLATE "C" NOT NULL CHECK (kind IN ({_in(JEV_KINDS)})),
    rule_answer       TEXT COLLATE "C" NOT NULL,
    jev_answer        TEXT COLLATE "C",
    jev_probabilities TEXT COLLATE "C",
    jev_confidence    DOUBLE PRECISION,
    status            TEXT COLLATE "C" NOT NULL CHECK (status IN ({_in(JEV_STATUSES)})),
    reason            TEXT COLLATE "C" NOT NULL DEFAULT '',
    outcome           TEXT COLLATE "C",
    jev_model         TEXT COLLATE "C" NOT NULL DEFAULT '',
    latency_ms        BIGINT,
    created_at        TEXT COLLATE "C" NOT NULL,
    outcome_at        TEXT COLLATE "C"
);
CREATE INDEX idx_jev_shadow_key ON jev_shadow(key);
"""

#: RT-P1-EXEC-OWNERSHIP: exec-ownership columns on ``items``.  These land as PG
#: migration 7 because migration 6 already shipped with the JEV shadow table
#: (#96, merged first).  The store records the columns when a set-state move
#: carries a ``(workflow_id, run_id, attempt)`` run; see ``store_cards._exec_check``.
#: sq5: ``exec_principal`` binds the owner to the worker principal that recorded
#: it (V2-1) and ``exec_retired_runs`` is the retired-run fence every owner clear
#: keeps (V1-1) -- both are additive parts of the SAME migration 7 and of the
#: SQLite v13 upgrade path, so ``LATEST`` stays 7.
_V7 = """
ALTER TABLE items ADD COLUMN IF NOT EXISTS exec_workflow_id TEXT COLLATE "C";
ALTER TABLE items ADD COLUMN IF NOT EXISTS exec_run_id TEXT COLLATE "C";
ALTER TABLE items ADD COLUMN IF NOT EXISTS exec_attempt BIGINT;
ALTER TABLE items ADD COLUMN IF NOT EXISTS exec_principal TEXT COLLATE "C";
ALTER TABLE items ADD COLUMN IF NOT EXISTS exec_retired_runs TEXT COLLATE "C";
"""

_V8 = """
CREATE TABLE oversight_tokens (
    id           BIGINT PRIMARY KEY,
    token_sha256 TEXT COLLATE "C" NOT NULL UNIQUE,
    principal    TEXT COLLATE "C" NOT NULL,
    generation   BIGINT NOT NULL,
    scope        TEXT COLLATE "C" NOT NULL DEFAULT 'plan-write',
    minted_by    TEXT COLLATE "C",
    go_decision  TEXT COLLATE "C",
    mint_reason  TEXT COLLATE "C",
    created_at   TEXT COLLATE "C" NOT NULL,
    expires_at   TEXT COLLATE "C" NOT NULL,
    revoked_at   TEXT COLLATE "C"
);
CREATE INDEX idx_oversight_tokens_live ON oversight_tokens(principal, expires_at);
CREATE TRIGGER trg_oversight_tokens_revoke_only_update BEFORE UPDATE ON oversight_tokens
    FOR EACH ROW WHEN (NOT (
        OLD.revoked_at IS NULL AND NEW.revoked_at IS NOT NULL
        AND OLD.id IS NOT DISTINCT FROM NEW.id
        AND OLD.token_sha256 IS NOT DISTINCT FROM NEW.token_sha256
        AND OLD.principal IS NOT DISTINCT FROM NEW.principal
        AND OLD.generation IS NOT DISTINCT FROM NEW.generation
        AND OLD.scope IS NOT DISTINCT FROM NEW.scope
        AND OLD.expires_at IS NOT DISTINCT FROM NEW.expires_at
        AND OLD.created_at IS NOT DISTINCT FROM NEW.created_at
        AND OLD.minted_by IS NOT DISTINCT FROM NEW.minted_by
        AND OLD.go_decision IS NOT DISTINCT FROM NEW.go_decision
        AND OLD.mint_reason IS NOT DISTINCT FROM NEW.mint_reason))
    EXECUTE FUNCTION pgk_reject('oversight tokens are revoke-only');
CREATE TRIGGER trg_oversight_tokens_append_only_delete BEFORE DELETE ON oversight_tokens
    FOR EACH ROW EXECUTE FUNCTION pgk_reject('oversight tokens are revoke-only');

CREATE TABLE oversight_ops (
    id          BIGINT PRIMARY KEY,
    ts          TEXT COLLATE "C" NOT NULL,
    token_id    BIGINT NOT NULL,
    principal   TEXT COLLATE "C" NOT NULL,
    generation  BIGINT NOT NULL,
    batch_ref   TEXT COLLATE "C" NOT NULL,
    op_index    BIGINT NOT NULL,
    op          TEXT COLLATE "C" NOT NULL,
    key         TEXT COLLATE "C",
    finding_id  TEXT COLLATE "C" NOT NULL DEFAULT '',
    reason      TEXT COLLATE "C" NOT NULL DEFAULT '',
    outcome     TEXT COLLATE "C" NOT NULL CHECK (outcome IN ('applied','denied')),
    code        TEXT COLLATE "C",
    event_seq   BIGINT
);
CREATE INDEX idx_oversight_ops_ts ON oversight_ops(principal, ts);
CREATE INDEX idx_oversight_ops_key ON oversight_ops(key);
CREATE TRIGGER trg_oversight_ops_append_only_update BEFORE UPDATE ON oversight_ops
    FOR EACH ROW EXECUTE FUNCTION pgk_reject('oversight_ops is append-only');
CREATE TRIGGER trg_oversight_ops_append_only_delete BEFORE DELETE ON oversight_ops
    FOR EACH ROW EXECUTE FUNCTION pgk_reject('oversight_ops is append-only');
CREATE TRIGGER trg_oversight_ops_append_only_truncate BEFORE TRUNCATE ON oversight_ops
    FOR EACH STATEMENT EXECUTE FUNCTION pgk_reject('oversight_ops is append-only');
CREATE TRIGGER trg_oversight_tokens_append_only_truncate BEFORE TRUNCATE ON oversight_tokens
    FOR EACH STATEMENT EXECUTE FUNCTION pgk_reject('oversight tokens are revoke-only');
"""

from .host_samples_rollup import ACL_DDL as HOST_SAMPLES_ACL_DDL, DDL as HOST_SAMPLES_DDL

#: Logical twin of ``schema.GRANTS_DDL``: the l1 apply grants (KEEPER-PROJECT-SCOPED-L1-APPLY).
_V13 = """
CREATE TABLE apply_grants (
    principal  TEXT COLLATE "C" NOT NULL,
    project    TEXT COLLATE "C" NOT NULL,
    granted_by TEXT COLLATE "C" NOT NULL,
    granted_at TEXT COLLATE "C" NOT NULL,
    PRIMARY KEY (principal, project)
);
"""

from .schema_guards import RECEIPTS_IMPORT, RECEIPTS_TABLE

_V15 = RECEIPTS_TABLE.replace(" TEXT", ' TEXT COLLATE "C"') + RECEIPTS_IMPORT + """
CREATE TRIGGER trg_op_receipts_append_only_update BEFORE UPDATE ON op_receipts
    FOR EACH ROW EXECUTE FUNCTION pgk_reject('op_receipts is append-only');
CREATE TRIGGER trg_op_receipts_append_only_delete BEFORE DELETE ON op_receipts
    FOR EACH ROW EXECUTE FUNCTION pgk_reject('op_receipts is append-only');
CREATE TRIGGER trg_op_receipts_append_only_truncate BEFORE TRUNCATE ON op_receipts
    FOR EACH STATEMENT EXECUTE FUNCTION pgk_reject('op_receipts is append-only');
"""

_V17 = """
CREATE TABLE alerts (
    id         BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY,
    kind       TEXT COLLATE "C" NOT NULL CHECK (kind IN ('finding','refusal')),
    key        TEXT COLLATE "C",
    code       TEXT COLLATE "C",
    msg        TEXT COLLATE "C",
    first_seen TEXT COLLATE "C",
    last_seen  TEXT COLLATE "C",
    n          BIGINT NOT NULL DEFAULT 1,
    state      TEXT COLLATE "C" NOT NULL DEFAULT 'open' CHECK (state IN ('open','resolved'))
);
CREATE INDEX idx_alerts_key ON alerts(key);
CREATE TABLE alert_log (
    id     BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY,
    ts     TEXT COLLATE "C",
    action TEXT COLLATE "C" NOT NULL,
    key    TEXT COLLATE "C",
    code   TEXT COLLATE "C",
    msg    TEXT COLLATE "C"
);
"""

_CARD_EFFORT = """
ALTER TABLE cards ADD COLUMN IF NOT EXISTS level TEXT COLLATE "C";
ALTER TABLE cards ADD COLUMN IF NOT EXISTS level_reason TEXT COLLATE "C";
"""

from .schema import ATTEMPT_SPAWN_COLUMNS, ATTEMPT_SPAWN_INDEXES

_SPAWN_ATTEMPTS = ("ALTER TABLE attempts ALTER COLUMN key DROP NOT NULL;\n"
        + "\n".join(f"ALTER TABLE attempts ADD COLUMN IF NOT EXISTS {name} {declaration};"
                    for name, declaration in ATTEMPT_SPAWN_COLUMNS)
        + ATTEMPT_SPAWN_INDEXES)

_CRITERIA_AMENDMENTS_PG = CRITERIA_AMENDMENTS_TABLE.replace(
    "TEXT", 'TEXT COLLATE "C"') + """
CREATE TRIGGER trg_criteria_amendments_update BEFORE UPDATE ON criteria_amendments
    FOR EACH ROW EXECUTE FUNCTION pgk_reject('criteria amendments are append-only');
CREATE TRIGGER trg_criteria_amendments_delete BEFORE DELETE ON criteria_amendments
    FOR EACH ROW EXECUTE FUNCTION pgk_reject('criteria amendments are append-only');
CREATE TRIGGER trg_criteria_amendments_truncate BEFORE TRUNCATE ON criteria_amendments
    FOR EACH STATEMENT EXECUTE FUNCTION pgk_reject('criteria amendments are append-only');
"""

MIGRATIONS = (Migration(1, "baseline: sqlite schema v9", _V1),
              Migration(2, "design 3: cards, attempts, decisions, questions, answers, budget", _V2),
              Migration(3, "projector: applied, watermark, alarms", PROJECTOR_PG),
              Migration(4, "governor: metrics", _V4),
              Migration(5, "locks: merge_locks", _V5),
              Migration(6, "jev: jev_shadow", _V6),
              Migration(7, "exec ownership: items exec_workflow_id/exec_run_id/exec_attempt"
                           "/exec_principal/exec_retired_runs", _V7),
              Migration(8, "oversight: tokens, ops audit", _V8),
              Migration(9, "bus: durable messages", MESSAGES_DDL), Migration(10, "federation jobs", SPAWNER_DDL),
              Migration(11, "placement rules", PLACEMENT_RULES_DDL),
              Migration(12, "host samples", HOST_SAMPLES_DDL),
              Migration(13, "l1 apply grants", _V13),
              Migration(14, "host samples: partition function not executable by PUBLIC",
                        HOST_SAMPLES_ACL_DDL),
              Migration(15, "keeper write receipts", _V15),
              Migration(16, "keeper scoped event audience",
                        EVENT_AUDIENCE_DDL.replace("TEXT", 'TEXT COLLATE "C"')),
              Migration(17, "alerts table", _V17),
              Migration(18, "landing stages",
                        LANDING_STAGES_V18_DDL.replace("TEXT NOT NULL", 'TEXT COLLATE "C" NOT NULL')),
              Migration(19, "landing train settlement",
                        LANDING_TRAINS_DDL.replace("TEXT", 'TEXT COLLATE "C"')),
              Migration(20, "landing CI jobs",
                        LANDING_JOBS_DDL.replace("TEXT", 'TEXT COLLATE "C"')),
              Migration(21, "landing claim bases",
                        LANDING_CLAIMS_DDL.replace("TEXT", 'TEXT COLLATE "C"')),
              Migration(22, "item incident log index", INCIDENTS_DDL),
              Migration(23, "card effort decision", _CARD_EFFORT),
              Migration(24, "spawn attempt outcomes", _SPAWN_ATTEMPTS),
              Migration(25, "claim definition event index", CLAIM_DEFINITION_INDEX_DDL),
              Migration(26, "criteria amendments", _CRITERIA_AMENDMENTS_PG),
              Migration(27, "definition design reference",
                        'ALTER TABLE items ADD COLUMN IF NOT EXISTS design_ref TEXT COLLATE "C";'),
              Migration(28, "landing step journal stage names",
                        "ALTER TABLE landing_stages DROP CONSTRAINT IF EXISTS landing_stages_stage_check, "
                        f"ADD {LANDING_STAGE_CONSTRAINT};"),
              Migration(29, "bus: server-issued delivery receipts", ACK_PG))
LATEST = MIGRATIONS[-1].version

_TABLE = re.compile(r"CREATE TABLE (?:IF NOT EXISTS )?(\w+) \(\n(.*?)\n\)(?: PARTITION BY RANGE \([^)]*\))?;", re.S)
_COLUMN = re.compile(r'^    "?(\w+)"?\s+\S')
_NOT_COLUMNS = frozenset({"PRIMARY", "CHECK", "UNIQUE", "CONSTRAINT", "FOREIGN"})


def registry_version(source):
    """The latest version of the top-level ``MIGRATIONS`` registry in *source* (the text of this file at some
    revision), read by AST and never executed. One reader for the batch land gate, ``pg go-row check`` and
    the Rust train gate (``plangraph land-train keeper-schema``, which embeds this function). ``ValueError``
    when the registry is missing, repeated, not a tuple of ``Migration(N, ...)`` calls numbered 1..n, written
    by anything but the one top-level assignment (``+=``, an annotated assignment, an import, a def,
    ``global``, a loop target, a ``match`` capture), when the module rebinds names dynamically (``exec``,
    ``globals``, ``setattr``, a star import, ...) or redefines ``Migration``, or when the source does not
    parse."""
    # Self-contained: the Rust train gate runs only this function, so its helpers live inside it.
    dynamic_names = frozenset({"exec", "eval", "compile", "globals", "locals", "vars", "setattr", "delattr",
                               "getattr", "__import__", "__builtins__", "__dict__", "modules", "import_module"})
    allowed_imports = frozenset({"__future__", "ast", "re", "dataclasses"})  # absolute imports; the rest is opaque
    def binding_writes(tree, name):
        """How many places in *tree* bind *name* (assignment, loop, import, def, global, capture)."""
        writes = 0
        for node in ast.walk(tree):
            if isinstance(node, ast.Name) and node.id == name and not isinstance(node.ctx, ast.Load):
                writes += 1
            elif isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef, ast.ExceptHandler)):
                writes += node.name == name
            elif isinstance(node, ast.alias):
                writes += (node.asname or node.name.split(".")[0]) == name
            elif isinstance(node, (ast.Global, ast.Nonlocal)):
                writes += name in node.names
            elif type(node).__name__ in ("MatchAs", "MatchStar"):  # pattern captures (3.10+)
                writes += node.name == name
            elif type(node).__name__ == "MatchMapping":
                writes += node.rest == name
        return writes

    try:
        tree = ast.parse(source)
        registry, = [node.value for node in tree.body if isinstance(node, ast.Assign)
                     and any(isinstance(target, ast.Name) and target.id == "MIGRATIONS"
                             for target in node.targets)]
        writes = binding_writes(tree, "MIGRATIONS")
        # bare names, attribute forms (builtins.exec, sys.modules), aliases and reflective module imports
        dynamic = sorted({node.id for node in ast.walk(tree) if isinstance(node, ast.Name)
                          and node.id in dynamic_names}
                         | {node.attr for node in ast.walk(tree) if isinstance(node, ast.Attribute)
                            and node.attr in dynamic_names - {"compile"}}  # re.compile
                         | {alias.name.split(".")[-1] for node in ast.walk(tree)
                            if isinstance(node, (ast.Import, ast.ImportFrom)) for alias in node.names
                            if alias.name.split(".")[-1] in dynamic_names}
                         | {name.split(".")[0] for node in ast.walk(tree)
                            for name in ([a.name for a in node.names] if isinstance(node, ast.Import)
                                         else [node.module or ""] if isinstance(node, ast.ImportFrom) and not node.level
                                         else [])
                            if name.split(".")[0] not in allowed_imports})
        # every dunder attribute (__globals__, __setattr__, __dict__, ...) and dunder name but __all__ and __name__ reaches
        # module state reflectively
        dynamic = sorted(set(dynamic) | {node.attr for node in ast.walk(tree) if isinstance(node, ast.Attribute)
                                         and node.attr.startswith("__") and node.attr.endswith("__") and node.attr != "__name__"}
                         | {node.id for node in ast.walk(tree) if isinstance(node, ast.Name)
                            and node.id.startswith("__") and node.id.endswith("__") and node.id not in ("__all__", "__name__")})
        if dynamic:
            raise ValueError("the module rebinds names dynamically (" + ", ".join(dynamic) + ")")
        if any(isinstance(node, ast.Attribute) and not isinstance(node.ctx, ast.Load) for node in ast.walk(tree)):
            raise ValueError("an attribute is assigned or deleted")
        for node in tree.body:
            if isinstance(node, ast.ClassDef) and node.name == "Migration":
                frozen = [d for d in node.decorator_list if isinstance(d, ast.Call)
                          and isinstance(d.func, ast.Name) and d.func.id == "dataclass"
                          and [(k.arg, k.value.value) for k in d.keywords
                               if isinstance(k.value, ast.Constant)] == [("frozen", True)]
                          and len(d.keywords) == 1
                          and not d.args]
                if (len(node.decorator_list) != 1 or not frozen or node.bases or node.keywords
                        or any(not isinstance(item, ast.AnnAssign) and not (
                            isinstance(item, ast.Expr) and isinstance(item.value, ast.Constant))
                            for item in node.body)):
                    raise ValueError("Migration must be a plain frozen dataclass of annotated fields")
        if binding_writes(tree, "Migration") > (1 if any(isinstance(node, ast.ClassDef) and node.name == "Migration"
                                                         for node in tree.body) else 0):
            raise ValueError("Migration must be bound at most once, and only by a top-level class")
        if any(isinstance(node, ast.ImportFrom) and any(a.name == "*" for a in node.names)
               for node in ast.walk(tree)):
            raise ValueError("a star import can rebind MIGRATIONS")
        if writes != 1:
            raise ValueError("MIGRATIONS is written other than by its one top-level assignment")
        if not isinstance(registry, ast.Tuple):
            raise ValueError("the registry must be a tuple, which nothing can append to")
        versions = [entry.args[0].value for entry in registry.elts
                    if isinstance(entry, ast.Call) and isinstance(entry.func, ast.Name)
                    and entry.func.id == "Migration"]
        if (not versions or len(versions) != len(registry.elts)
                or any(type(version) is not int for version in versions)
                or versions != list(range(1, len(versions) + 1))):
            raise ValueError("migration versions must be consecutive from 1")
        return versions[-1]
    except (SyntaxError, AttributeError, IndexError, ValueError) as exc:
        raise ValueError(f"the MIGRATIONS registry is unreadable: {exc}") from None


def table_bodies(ddl: str) -> dict:
    """``{table: body text}`` of every ``CREATE TABLE`` in *ddl*."""
    return {m.group(1): m.group(2) for m in _TABLE.finditer(ddl)}


def parse_tables(ddl: str) -> dict:
    """``{table: [(column, declared NOT NULL)]}`` in declaration order (for the parity test)."""
    out = {}
    for name, body in table_bodies(ddl).items():
        cols = []
        for line in body.splitlines():
            m = _COLUMN.match(line)
            if m and m.group(1) not in _NOT_COLUMNS:
                cols.append((m.group(1), "NOT NULL" in line))
        out[name] = cols
    for match in re.finditer(
            r"ALTER TABLE (\w+) ADD COLUMN IF NOT EXISTS (\w+) ([^;]+);", ddl):
        table, column, declaration = match.groups()
        out.setdefault(table, []).append((column, "NOT NULL" in declaration))
    for table, column in re.findall(
            r"ALTER TABLE (\w+) ALTER COLUMN (\w+) DROP NOT NULL;", ddl):
        out[table] = [(name, required and name != column) for name, required in out[table]]
    return out
