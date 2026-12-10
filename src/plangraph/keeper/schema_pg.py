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
    the Rust train gate (``plangraph land-train keeper-schema``, which embeds this function).

    It is an allowlist: every top-level statement must be one of the forms this file really uses (the
    docstring, ``import ast``/``import re``, ``from __future__ import annotations``, ``from dataclasses import
    dataclass``, relative imports of plain names, a ``NAME = <plain expression>`` assignment, a function
    definition without decorators, ``@dataclass(frozen=True) class Migration`` with exactly the fields
    ``version: int, name: str, sql: str``, and the one ``MIGRATIONS = (Migration(N, ...), ...)`` tuple), and
    each name is bound once. Anything else (a second binding, an attribute store, a decorator, a loop, a
    star import, a dunder name, an unlisted call) raises ``ValueError``, so no statement can rebind the
    registry unseen. ``ValueError`` also when the registry is missing, not a tuple of ``Migration(N, ...)``
    calls numbered 1..n, or the source does not parse."""
    # Self-contained: the Rust train gate runs only this function, so its helpers live inside it.
    reserved = frozenset({"Migration", "MIGRATIONS", "dataclass", "ast", "re", "frozenset"})
    plain_calls = frozenset({"Migration", "frozenset", "_in"})
    methods = frozenset({"replace", "join", "compile", "format"})
    # the sibling modules that provide this file's DDL text; any other relative import refuses, because a
    # module's top level runs at import and could rebind the registry
    providers = frozenset({(1, "host_samples_rollup"), (1, "messages_schema"), (1, "placement_rules_schema"),
                           (1, "schema"), (1, "schema_guards"), (1, "schema_pg_baseline"),
                           (1, "schema_pg_spawner"), (2, "projector.ddl")})
    in_helper = ast.dump(ast.parse("def _in(values):\n    return \",\".join(f\"'{v}'\" for v in values)\n").body[0])
    fields = [("version", "int"), ("name", "str"), ("sql", "str")]

    def refuse(why):
        raise ValueError(why)

    def dunder(name):
        return name.startswith("__") and name.endswith("__")

    def plain(node):
        """Whether *node* is a side-effect-free expression of the forms this file's DDL text uses."""
        if isinstance(node, ast.Constant):
            return True
        if isinstance(node, ast.Name):
            return isinstance(node.ctx, ast.Load) and not dunder(node.id)
        if isinstance(node, ast.JoinedStr):
            return all(plain(value) for value in node.values)
        if isinstance(node, ast.FormattedValue):
            return plain(node.value) and (node.format_spec is None or plain(node.format_spec))
        if isinstance(node, ast.BinOp):
            return isinstance(node.op, (ast.Add, ast.Mod)) and plain(node.left) and plain(node.right)
        if isinstance(node, ast.UnaryOp):
            return isinstance(node.op, ast.USub) and plain(node.operand)
        if isinstance(node, (ast.Tuple, ast.List, ast.Set)):
            return all(plain(element) for element in node.elts)
        if isinstance(node, ast.Subscript):
            return plain(node.value) and plain(node.slice)
        if isinstance(node, ast.GeneratorExp):     # comprehension variables are local to it
            return (plain(node.elt) and len(node.generators) == 1 and not node.generators[0].ifs
                    and not node.generators[0].is_async and plain(node.generators[0].iter)
                    and all(isinstance(t, ast.Name) and t.id not in reserved | plain_calls and not dunder(t.id)
                            for t in ast.walk(node.generators[0].target)
                            if not isinstance(t, (ast.Tuple, ast.Store))))
        if isinstance(node, ast.Attribute):
            return not dunder(node.attr) and plain(node.value)
        if isinstance(node, ast.Call):
            callee = node.func
            named = isinstance(callee, ast.Name) and callee.id in plain_calls
            method = isinstance(callee, ast.Attribute) and callee.attr in methods and plain(callee.value)
            return ((named or method) and all(plain(arg) for arg in node.args)
                    and all(keyword.arg is not None and plain(keyword.value) for keyword in node.keywords))
        return False

    bound = set()

    def bind(name):
        if name in bound:
            refuse(f"{name} is bound more than once")
        bound.add(name)

    try:
        tree = ast.parse(source)
        registry = None
        for node in tree.body:
            if isinstance(node, ast.Expr) and isinstance(node.value, ast.Constant) and isinstance(node.value.value, str):
                continue
            if isinstance(node, ast.Import):
                for alias in node.names:
                    if alias.asname or alias.name not in ("ast", "re"):
                        refuse("only plain `import ast` and `import re` are allowed")
                    bind(alias.name)
            elif isinstance(node, ast.ImportFrom):
                names = [(alias.name, alias.asname) for alias in node.names]
                if node.level == 0:
                    if (node.module, names) not in (("__future__", [("annotations", None)]),
                                                    ("dataclasses", [("dataclass", None)])):
                        refuse(f"import from {node.module} is not allowed")
                    if node.module == "dataclasses":
                        bind("dataclass")
                else:
                    if (node.level, node.module) not in providers or any(name == "*" for name, _ in names):
                        refuse(f"relative import of {node.module} is not one of this file's DDL providers")
                    for name, alias in names:
                        target = alias or name
                        if target in reserved or target == "_in" or dunder(target):
                            refuse(f"an import binds {target}")
                        bind(target)
            elif isinstance(node, ast.Assign):
                if len(node.targets) != 1 or not isinstance(node.targets[0], ast.Name):
                    refuse("only `NAME = value` assignments are allowed")
                name = node.targets[0].id
                if dunder(name) and name != "__all__":
                    refuse(f"assignment to {name}")
                bind(name)
                if name == "MIGRATIONS":
                    registry = node.value
                elif name in reserved or name == "_in" or not plain(node.value):
                    refuse(f"the value of {name} is not a plain expression")
            elif isinstance(node, ast.FunctionDef):
                if node.decorator_list or node.name in reserved or dunder(node.name):
                    refuse(f"function {node.name} is not allowed")
                args = node.args
                every = args.posonlyargs + args.args + args.kwonlyargs + [a for a in (args.vararg, args.kwarg) if a]
                if not all(plain(default) for default in args.defaults + [d for d in args.kw_defaults if d]):
                    refuse(f"function {node.name} has a non-plain default")
                if not all(plain(note) for note in [a.annotation for a in every] + [node.returns] if note):
                    refuse(f"function {node.name} has a non-plain annotation")
                if node.name == "_in" and ast.dump(node) != in_helper:
                    refuse("_in is not the known helper")
                bind(node.name)
            elif isinstance(node, ast.ClassDef):
                body = [item for item in node.body if not (isinstance(item, ast.Expr) and isinstance(item.value, ast.Constant))]
                decorator = node.decorator_list[0] if len(node.decorator_list) == 1 else None
                if (node.name != "Migration" or node.bases or node.keywords
                        or not (isinstance(decorator, ast.Call) and isinstance(decorator.func, ast.Name)
                                and decorator.func.id == "dataclass" and not decorator.args
                                and [(k.arg, ast.dump(k.value)) for k in decorator.keywords]
                                == [("frozen", ast.dump(ast.Constant(True)))])
                        or [(item.target.id, item.annotation.id) for item in body
                            if isinstance(item, ast.AnnAssign) and item.value is None
                            and isinstance(item.target, ast.Name) and isinstance(item.annotation, ast.Name)] != fields
                        or len(body) != len(fields)):
                    refuse("Migration must be a plain frozen dataclass with version: int, name: str, sql: str")
                bind("Migration")
            else:
                refuse(f"a {type(node).__name__} statement is not an allowed top-level form")
        if not isinstance(registry, ast.Tuple):
            refuse("the registry must be one top-level tuple, which nothing can append to")
        versions = []
        for entry in registry.elts:
            if not (isinstance(entry, ast.Call) and isinstance(entry.func, ast.Name) and entry.func.id == "Migration"
                    and entry.args and not entry.keywords and plain(entry)
                    and isinstance(entry.args[0], ast.Constant) and type(entry.args[0].value) is int):
                refuse("every registry entry must be Migration(N, ...)")
            versions.append(entry.args[0].value)
        if not versions or versions != list(range(1, len(versions) + 1)):
            refuse("migration versions must be consecutive from 1")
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
