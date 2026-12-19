# Batch files (`tools/apply_batch.py`)

A **batch** is an ordered list of ops the router replays against the keeper
HTTP API as the token's principal. The applier verifies the batch's
`source_sha256` against its `source` file *before any call* (live and
`--dry-run` alike). The sha256 pins the exact content of the source file
(its bytes); any change to the source file invalidates the batch. The batch
applies the ops as ONE atomic `apply_ops` call by default (all or nothing;
see "Atomic mode"); `--per-op` replays them one verb at a time and stops at
the first refusal.

## Format (YAML)

```yaml
batch: X7d-demo            # label
principal: router          # recorded owner; must match the token's whoami
base_seq: <int>            # optional: event seq the author read the plan at
source: plan/batch.md      # hashed source file (relative => batch file's dir)
source_sha256: <hex>       # sha256 of `source`; mismatch => refuse, exit 1
ops:                       # applied in order
  - {op: create, item: {<create_items fields>}}   # dict, or a list of dicts
  - {op: edit, key: project:ID, fields: {...}}
  - {op: legacy_state, key: project:ID, state: claimed|in_review, note: ...}
  - {op: add_evidence, key: project:ID, kind: decision, ref: {id: D-1}, repo: ...}
  - {op: close_on_decision, key: project:ID}      # batch_ref = abspath@sha256
  - {op: cancel, key: project:ID, reason: ...}
  - {op: priority, key: project:ID, priority: <int>}   # router set_priority, same transaction
  - {op: rehome, key: project:ID, new_project: <project>, host: <host or omit>}
  - {op: set_kind, key: project:ID, kind: question|operator_task}   # router: open lane -> operator item
  - {op: add_dep, key: project:ID, dep: <key or bare id>}           # link one dependency (router)
  - {op: remove_dep, key: project:ID, dep: <key or bare id>}        # unlink one dependency (router)
```

Top-level optional `base_seq: <int>` (the event seq the author read the plan
at). Edit/cancel ops whose item has any event with seq > base_seq make the whole
atomic batch refuse with `conflict`, msg
`base_seq <n>: changed after base_seq: <keys>`, listing ALL stale keys, nothing
applied; not available with `--per-op` (exit 2); other ops are not checked;
keys created earlier in the batch are never stale.
The dry-run deadline warning applies to atomic batches over 100 operations.

`rehome` only moves OPEN, non-done items (the keeper refuses others) and records an alias `old -> new`.

`add_dep`/`remove_dep` change exactly ONE entry of `key`'s `depends_on` (a bare
`dep` id means the item's own project, then the alias table) and run every
check the `edit` op runs, in the same transaction. A dep `add_dep` already has
or `remove_dep` lacks writes nothing and appends no event: the result carries
`warnings` (`dependency <key> already present` / `dependency <key> not
present`). A dep naming an item the keeper holds `cancelled` is dropped from
the resulting list with `warning: dropped cancelled dependency <key>` instead
of refusing (a full `edit` of `depends_on` drops it the same way); an unknown
dep key is refused as before.

`edit` fields.depends_on may be a list (replaces the whole list, as before) or
{add: [...], remove: [...]} applied to the item's current deps in the
transaction; result carries `dropped_deps` (deps no longer present after the
edit, including cancelled ones dropped); apply_batch prints
`dropped dependency <dep> from <key>`.

Only the keys shown above are allowed (per op and top level); duplicate YAML
keys are refused. Keys are `project:ID`. A multi-item `create` lists every
item key in `plan`/`ok` lines. `--token-file` is required and never printed.

## Usage

```
python3 tools/apply_batch.py BATCH.yaml --url http://127.0.0.1:${KEEPER_PORT} \
    --token-file PATH [--dry-run] [--allow-stale] [--preview] [--from N] [--per-op] [--allow-no-whoami]
```

`--dry-run` prints the tool checkout's commit and fetches `origin/main` to count
missing commits. A checkout behind `origin/main` exits 4 unless `--allow-stale`
is passed. When the fetch fails, the dry run reports `unknown, no fetch`.
The dry run uses the native `plangraph apply-batch-dry-run` command and
loads the checkout's Keeper validators through Python. The script uses
`plangraph` from `PATH` or invokes Cargo when the source checkout is available.
The checkout's Python runtime must be available on the host.
Linux and macOS builds record the configured interpreter's shared-library
directory so hooks can invoke the CLI with a clean environment.
Refusals identify the original batch operation. The dry run checks definition
text lengths, review tiers and the serialized request body before reporting
the plan. A reachable Keeper validates the batch in a transaction that rolls
back and reports `preview: nothing applied (dry run on the keeper)`. An offline
dry run checks the submitted definitions locally. `--preview` and changes to
stored `done_criteria` require a Keeper connection. Plans flag replacements of
the entire `depends_on` list.
`--from N` resumes at op N (1..ops, else exit 2). A live run first prints
`acting as <name> (<role>)` from `whoami` and refuses on principal/role
mismatch. Whoami failures (including no-route) refuse with exit 2 unless
`--allow-no-whoami` is given, in which case a warning is printed and the
batch continues. Output: one `ok` per op, then
`summary: ... (applied <k> of <n>[, skipped <m> (before --from)])`,
exit 0; on refusal `op <n> <op> <key>: <code> <message>` plus
`resume with --from <n>`, exit 1.
`ref` must be a mapping; `kind`/`note`/`reason`/
`state`/`repo`/`key`/`dep` must be strings, `fields` a JSON-encodable mapping; unhashable
YAML keys are refused (`invalid mapping key`); relative `source` resolves beside the batch file's real path (after symlinks). Token must be printable ASCII without whitespace; non-UTF-8 token files exit 2 with exception class name only.

## Atomic mode (default) and `--per-op`

By default the whole file (from `--from N`) is sent as one `apply_ops` call
(router only): the keeper applies every op in one PostgreSQL transaction with the
same per-op auth/state checks as the single verbs, validates the whole graph
once at the end, and appends all events in that transaction. Later ops see
earlier ones, so "create a leaf, then link it from the goal" works in one batch
(it fails per-op). Any refusal rolls back every op: the output is
`op <n> <op> <key>: <code> <message>` (`n` in the batch file's numbering, even
with `--from`), `nothing applied (the whole batch was rolled back)`, exit 1; no
`resume with --from` hint, because nothing was applied. `close_on_decision` uses
the batch's hashed `source` as its `batch_ref`. Exit codes are unchanged.
`--per-op` keeps the old behaviour: one call per op, partial progress, resume
hint.

A refusal that no single op owns (the final whole-graph validation found a new
problem on an item no op of the batch touched, e.g. an edit that leaves another
item unreachable) is reported as `op - validate: <code> <message>`, with
`apply_batch` printing `op <first-op-number> ...` only when the keeper names no
op at all. An unparseable or short 2xx reply from the keeper exits non-zero
(`error: unreadable or short keeper reply ...`): the applier never prints
`applied N of N` on a guess.
