# Seats and writers come from `route`, never from the caller (D-3198)

Callers (L1 prompts, router rulings) do not name legs. For reviews:

```bash
python -m plangraph.spawner.cli route --card @card.json --role review --exclude-family claude --json
python -m plangraph.spawner.cli spawn --card @card.json --role review --exclude-family claude --seats "Review"
```

`--exclude-family` names the family EXCLUDED from review (the writer's), never a reviewer choice;
`--writer-family` is a deprecated alias that warns. A review card with a `diff_ref` also excludes the
families named by the `Writer` trailer of the head commit and refuses a leg of one, whatever the flag names.

MCP: `plangraph_agent_spawn` with `role: review`, `writer_families`, `seats: true`
and no `model_or_combo`. `--seats` spawns one run per seat `route` picked and
returns `{"seat_group": "seats-<hex>", "seats": [records], "seat_coverage": [...]}`
(also saved as `<state>/seat-groups/<seat_group>.json`); each seat record's
`plan.seat_coverage` holds only its own entry with the `seat_group`. A seat
refused before launch still gets its own refused record. A seat that fails over
falls through only to a spare leg of a family no other seat holds.
`route.review_seats` names planned slots; their family is final only after dispatch.
After fallthrough, each run's `plan.review_seats` contains only its chosen leg;
its coverage entry and the returned group's coverage name that leg and its actual
`family`, plus the canonical `keeper_family` (for example claude / anthropic).
Unfilled terminal slots have no resolved family and report
`distinct_family_unavailable` with the attempt's named reasons. Adapter snapshot
failures use `leg_state_snapshot_error`, never an `unknown` skip. The planned
route and resolved group explicitly say `second review family is anthropic`
when applicable. Whole spare families are reserved to one slot, including keeper
aliases and alternate legs; `eligible_families` records that reservation. Both
dispatch and record saves reject duplicate or unreserved resolved families.
The next leg's slot metadata is updated on re-route before launch or save;
neither route leg order nor policy rows change.
Live probe failures without a reason use `leg_probe_failed`; a missing host
readiness reason uses `host_not_ready`. Unfilled slots are never normalized as
families or advertised as a second Anthropic family.

* **Per writer part** (DECISIONS 3.2, D-3084): each writer family is covered by
  seats of other families (1 standard, 2 on high risk incl. one non-Claude),
  the same rule as `keeper/coverage.uncovered`. A seat may share a family with
  ANOTHER writer; a leg whose family is every writer's is excluded.
  Families are compared as the keeper names them (`review/family.py`: claude =
  `anthropic`, gpt = `openai`, qwen = `alibaba`, glm = `zhipu`, ...), and
  `seat_coverage` lists the parts each seat covers in those names. A writer
  family the keeper cannot resolve (`writer_key`, e.g. `openrouter`) refuses
  the review route: fail closed, never "any seat allowed".
* **Policy file** `src/plangraph/planner/route_policy.json` (or
  `PLANGRAPH_ROUTE_POLICY`): `banned_families` (kimi, deepseek), `off_families`
  (glm), `paused_harnesses` (`qodercli` review only, `agy` no seats). Skips are
  recorded as `banned_family` / `off_family` / `paused_harness`; a family may
  be named as the leg or as the keeper names it (`glm` or `zhipu`). Change the
  file, not code.
* **Inline-only legs** (`tool_mode: inline-only`: luna, mimo-pro) give no
  verdict in tool mode. Put `"diff_ref": {"repo": "/abs/path", "base": REV,
  "head": REV}` on the card; the spawner runs `git diff base...head` and
  inlines it for those legs only. Without `diff_ref` they are skipped
  (`inline_only_needs_diff`); a failing diff skips the leg
  (`inline_diff_failed: ...`) and the run falls through.
* **Registry data:** `catalog_models.harness` and `catalog_models.tool_mode`
  are catalog columns (schema, seed in `registry_columns.py` `PROVIDER_HARNESS` /
  `INLINE_ONLY_MODELS`, migration for older catalog files). Rows that lack a
  value (NULL) are derived after seeding and `import_json`; a value set on a
  non-seed row stays. A seed row is rewritten from the seed on every
  `init_and_seed` (`INSERT OR REPLACE`): change `INLINE_ONLY_MODELS`, not the
  catalog cell. A review route or spawn without a writer family (no
  `writer_families`, no `review_of`) refuses. An override whose
  row has no harness refuses with `override model missing registry data:
  harness` (the missing field is named).

## Read a saved review

Run `plangraph review inspect-run STATE RUN_ID` with the spawner state directory
and a completed review run ID. It reads `runs/RUN_ID/record.json` and its saved
`live.log`, then prints the chosen leg, harness, verdict, and finding lines as JSON.
Run the reader against an archived state directory to inspect a historical seat
without contacting its provider.

The reader handles rendered Claude, AGY, OpenCode, and Codex session output.
Broken AGY progress frames can be skipped. The final result must still parse.
A completed record whose saved stdout tail has a verdict but whose log cannot
supply one produces an error naming the run. Callers should surface that error
as a reader failure. A successful read with `verdict: null` means the rendered
answer had no verdict. The Rust spawner records the parsed value as
`review_verdict` or records a named `review_reader_error`. Review admission
still uses the existing head, files-read, and witness checks.

Back: [SPAWNER.md](SPAWNER.md).

## Post-land review queue

Run `pg --json review-missing --project PROJECT --since RFC3339` before
selecting post-land review work. Keeper reads the published merge scan and
checks stored passing seat receipts and cited spawner evidence by repository,
exact PR head, and item key.
The default window matches the alert window. The queue includes recorded lane
keys that still require review, including claimed or done lanes. Cancelled
lanes and those with `review_tier=none` are excluded.

Each entry is one merged PR head and lists the keys it carried and which of
those keys still lack a counted review. Review the head once with all its
keys in scope. Under D-6932(b), gate, deploy, auth, and secret paths come first
in that order. The landing diff is against the merge's first parent. A
request with unavailable repository evidence gives partial results and names
those repositories. Treat that result as incomplete before dispatching.

`pg alerts --project PROJECT` and `pg digest` report the most recently
observed queue count with its window, observation time, and completeness.
The view reads published merge evidence and runs the local Plangraph reducer.
A cold or moved index needs the next merge scan. A missing native binary is
reported as unavailable. The Plan-order dispatcher selects seats and applies
the existing review admission checks.
