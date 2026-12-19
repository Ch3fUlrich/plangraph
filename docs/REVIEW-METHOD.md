# Review method

A seat without a parseable verdict supplies no approval. Transport resets get
three bounded retries before recovery tries an unattempted admitted leg.
Recovery defers MiMo Pro until the other eligible legs have been tried,
including when the route lists MiMo Pro before those legs. A review with no
valid answers reports `NOREVIEW`.

Review policy lives in `plangraph.settings`, never in the keeper database.
Defaults: `mode = "batch"`, seats `{standard: 1, high: 2}`,
`distinct_families = true`, `family_source = "D-1704"`, `max_rounds = 8` (the ceiling of the writer round stop rule, owned by `rust/pg-spawnd/src/round_progress.rs`)
and `fixer_split_threshold = 10`.
The threshold controls connected-finding splitting; indivisible components may
exceed it. This setting does not add seat-count admission checks.

Set `PLANGRAPH_SETTINGS` to a JSON or TOML file. Relative paths resolve under
the nearest repository root. With no variable set, built-in defaults apply.
Resolution is field-wise: phase override > project override > global > defaults.
Seat maps merge by seat class. Invalid fields raise named `SettingsError`s.

```toml
[review_method]
mode = "batch"

[projects.demo.review_method]
mode = "per-item"

[phases."demo:PHASE".review_method]
mode = "batch"
max_rounds = 2
```

Inspect the effective value and its most specific contributing source:

```sh
python -m plangraph.settings show --project demo --phase demo:PHASE
```

The output is JSON. Phase plans publish top-level `review_method` and `review_scope`
(`"per-fixer"` only when both the global and the phase/project layers are per-item, as spawn admits, else `"batch"`; D-2817). Review cards carry
`review_scope` only when `role == "review"`. The orchestrator passes the plan's
`review_scope` as `--review-scope` / `review_scope` on `role=review` spawns.
Spawn CLI `--review-scope` (on `spawn` only) and MCP `review_scope` accept these same scope values.
A review spawn requesting `per-fixer` under batch policy raises `SpawnRefused`
with reason/code `review_method_batch_per_fixer`, including audited overrides.
Per-item policy allows that scope. A "per-fixer seat" is a review spawn with
`review_scope=per-fixer`. Finding 3 (by design): a review spawn with
no explicit scope is admitted in any mode -- only an explicit per-fixer
scope (argument or stamped `card["review_scope"]`) is refused.

## Enforcement boundaries

`source` is the most-specific contributing layer label (not a filename), not
per-field provenance. It never exposes an absolute settings path.
Policies are deliberately read per call: edits take effect without restart.
The guard reading the policy file twice (potential TOCTOU) and per-call re-read are intended:
policy changes take effect dynamically without daemon restarts.
Policy layers are never loosened by the card (R2): the card's `project`/`phase`/
`key` are caller-chosen, so spoofing them cannot reach a per-item override (R3).
Per-item layers come from a trusted keeper `item` (the keeper item's `key`
plus optional `phase`/`track`, supplied by keeper/planner code that read it from
the store) passed as `item=` to `enforce_review_scope`, `admit_review_scope`,
`fixer_threshold` and `admit_fixer_threshold`; those layers may loosen or
tighten. `item=` is for keeper/planner callers that hold a store item; no
production caller passes one yet, so production spawns use the global layers
plus the card-tighten layers.

Card layers only tighten (R3, D-2784). Spawner callers hold no keeper item, so
they also evaluate the layers the card's `project`/`phase` select, but those
layers can never loosen the trusted result: a per-fixer review scope is refused
when the trusted layers (global, plus `item` layers if given) OR the
card-selected layers resolve to `batch`, and the fixer threshold is
`min(trusted, card-selected)`. Spoofing card fields therefore cannot admit a
per-fixer seat or raise the threshold, while a phase/project policy that
tightens to `batch` or lowers the threshold is honoured on every spawn path
(every caller that passes the card: spawner CLI, runner and `SpawnService`
admission; `plan_spawn` and `SpawnService` fixer splitting for the threshold).
If the card-selected layers
cannot be resolved, per-fixer is refused and the threshold is the trusted one.

The settings root is never taken from the card (R1): `card["repo_root"]` is
ignored everywhere. Root resolution is an explicit `root=` argument passed by
server-side code (phase plans take it from `PG_PHASE_REPO_ROOT`), else
`PLANGRAPH_REPO_ROOT`, else the nearest `.git` ancestor of cwd, else cwd.

Only per-fixer refusal and fixer threshold are enforced.
`seats`, `max_rounds`, `distinct_families`, `family_source`, and ONE-review count are ADVISORY
(published in plan, not enforced): they do not configure routing seats, enforce family diversity,
limit rounds, or trigger replanning. No seat-count admission API is provided.
The sample `max_rounds` override above changes displayed policy only.
Interim (D-2905): opencode free seat legs with every tool denied count by their request-side session-store model (witness_kind request-side-opencode-store); a response-side source (gateway logs) replaces this when it exists.

Batch ONE-review is an advisory plan-time orchestration convention, not an admission
guarantee: admission has no batch count. The phase planner currently cannot
guarantee one review card: it reports existing keeper cards, does not synthesize
missing review cards, and retains multiple existing review cards. Consumers
must schedule one batch review per phase. Scope admission alone is not a count
check. This limitation is intentional pending orchestration support.

Spawn admission rejects an explicit scope on a non-review spawn with
`SpawnRefused('review_scope only valid for role=review')`, including model and
leg overrides. The underlying settings validator raises `SettingsError`. Both stamped and explicit scopes are validated before choosing the effective
scope. Stamped scopes are evaluated against current project/phase policy.

## Policy refusals vs. malformed input

For a follow-up, pass the prior verdict's commit as `--previous-head` to
`plangraph review`. The command resolves the two revisions and refuses an
empty commit range with `NO-NEW-COMMITS` before fetching or starting seats.
The progress check also applies when `--run` supplies the current review head
from the writer's saved record.

| Category | Condition | Reported as | Reason / code |
|---|---|---|---|
| Policy refusal | Batch policy in effect and `review_scope="per-fixer"` | `SpawnRefused` (exit code 2) | `review_method_batch_per_fixer` |
| Policy refusal | Settings file missing, unreadable, or invalid JSON/TOML | `SpawnRefused` (exit code 2) | `review_method_invalid` |
| Policy refusal | Settings file missing, unreadable, or invalid JSON/TOML (phase runner) | `Refused` | `validation` (message prefix `review_method_invalid:`) |
| Malformed input | Unsupported `review_scope` value (not `batch` or `per-fixer`) | `SpawnRefused` (exit code 2 at spawn admission) | `review_scope: expected batch or per-fixer` |
| Malformed input | `review_scope` provided when `role != "review"` | `SpawnRefused` (exit code 2 at spawn admission) | `review_scope only valid for role=review` |
| Malformed input | Unknown field name in settings override | `SettingsError` / `ValueError` | `<name>: unknown review_method setting` |

## Native Muse verdicts

Muse seats request ACCEPT or REQUEST_CHANGES. The native verdict reader also
accepts PASS and FAIL from Muse receipts and applies the same head and file
evidence checks.

## Review in parts

A native batch review must cite a path in its reviewed diff. Paths without an
extension count. If the writer discards a verdict as weak, its final diagnostic
includes the first finding when one was reported.

`plangraph review` uses one pinned comparison. The manifest records the base,
head, scopes, and patch digests. The defaults are 12 changed files, 256 KiB of
patch bytes, and three attempts per part. Approved families review every scope.
An integration scope checks changed contracts against callers and readers
outside their file scopes. Findings are deduplicated and each needs a check
against the pinned checkout before it is passed to the writer.

### Advisory review of a local checkout

Run `plangraph review --seats --repo PATH --head REV` to review a local
comparison. The default base is the merge base with `origin/main`, or the sole
root commit when the checkout has no `origin/main`. Pass `--base REV` to select
a different local base. Advisory reviews use the local
commits and print their verdict without a landing approval or a remote fetch.
Adding `--item` or `--approval` requests a landing review and its freshness check.
Use `plangraph review --run RUN_ID` on the writer host to take the base and head
from the saved implementation run. Local seats use a clean checkout of that head,
with a detached checkout under the Git common directory when tracked files are
dirty or the head differs. Both the seat's working directory and the pinned diff
reference point to that checkout.
For other repositories, the CLI locates the Python helpers through the local
Plangraph checkout in the host registry or through the installed Python package.

### Review a landed head

Pass the original comparison with `plangraph review --repo PATH --base BASE
--head HEAD --item KEY`. If the head is behind main, the CLI checks that the
base is an ancestor of the reviewed head and that the head is contained in
the same observed `origin/main` used by the freshness check. The seat and
approval name the original range.

The 400-line limit is informed by Cisco and SmartBear's field study of human
reviews. Magistrate's delegation prompt specifies groups of one to five related
files. The EMNLP 2025 experiment isolates context length from retrieval and
shows that length alone can reduce performance on tasks including coding.
These sources inform the planning defaults. They give no runtime measurement
for this implementation.
[Cisco and SmartBear case study](https://static0.smartbear.co/support/media/resources/cc/book/code-review-cisco-case-study.pdf), [Magistrate, Appendix B](https://openreview.net/attachment?id=V9pJJy2uRc&name=pdf), [Context Length Alone Hurts LLM Performance Despite Perfect Retrieval](https://aclanthology.org/2025.findings-emnlp.1264/)

Use `plangraph review --report` to read wall time, the slowest part, reviewer
families, findings by severity and part, and repeated seats. Select a head with
`--head SHA` or a run directory with `--state PATH`. A comparison receipt can
show HIGH findings absent from the split review. Missing comparison results
remain visible as incomplete evidence.

A native writer counts a finalized no-verdict seat with exit code 6 as a weak
review when the run identity, completion and head match. A routing deferral
leaves the exact head eligible for a later attempt.

## Pull request review and stored passes

Review each pull request to main before it enters the GitHub merge queue. Re-review
only the diff from the last reviewed head to the new head. A stored pass counts for
unchanged reviewed blobs, including after a main-only merge or a `.docs-map` union.
Follow the [landing rules](../AGENTS.md#branches-and-landing) for review coverage.

### Legacy train review receipts

The retired train gate reviewed the combined range. Its passing review wrote
`approval-<head>.txt` in the repository's `reviews` folder.
`plangraph review --gate --repo <path> --head <sha>` passes a head when such an
approval exists for it or for an ancestor. The recorded review base must lie on
`--base` (default `origin/main`) and produce the same unique merge base with the
reviewed head. The review must cover a range with a reviewed head beyond that
merge base. The approval must name its writer families and have at least two
passing reviewer families outside that set (`--families`).
For a split range, `plangraph review --dry-run` reads the pinned commits and
reports the manifest using configured scope limits before any seat preparation.
Live split approvals retain independent acceptance for every patch and
integration scope, including on large ranges. The gate counts the serving families in
`approval-<head>.joined.json` after validating the join against the text
approval's head, base and writer families.

The gate counts at most 300 changed lines (`--max-fix-lines`) across the commits
after the review and outside `--base`. For a two-parent merge, it counts changes
relative to Git's automatic remerge, so a clean merge of main adds zero lines.
Binary changes, submodule changes, and merges with more than two parents in the
fix tail require a fresh review because the gate cannot measure them in lines.
The command exits 0 on pass, 1 on refusal, and 2 on usage or Git errors.
The `REVIEW-GATE` result line identifies the candidate and gives the verdict
and its reason.
`--post-status <owner/repo>` sets the GitHub commit status `review-gate`, which the
legacy `beta` ruleset required before publication.

The legacy rollout targeted 25 minutes for a large split review and compared the
first three completed heads against their full diffs. Inspect any additional HIGH
against the pinned code.

For a native writer, a seat admission refusal or the writer's review deadline
ends its attached wait as `review_unseated`. The committed head remains the
unit of review and goes to alpha intake independently of the writer place.

A join requires authenticated serving witnesses. The current Rust launcher
does not attach a response-side witness for the configured OpenCode Go legs.
Their split groups remain unaccepted until those witnesses are available.

## Review a connected component

Build a SCIP index for the commit under review and run `pg-ctx nav-build --commit HEAD --scip FILE`.
Pass the reported index identity and the paths in scope to
`plangraph review-pack HEAD INDEX_ID COMPONENT PATH...`. The command reads the
committed `properties/COMPONENT.toml` alongside the index. Each component declares
`entry_points` and `invariants` as arrays of strings. The pack includes direct
callees and callers up to two levels away. Every line is a JSON slice of at most
256 KiB, including its newline, with the commit, index identity, component, slice number
and rows. Paths without SCIP coverage cause a refusal so a syntax-only index cannot
silently omit the call relationships.

Use `plangraph test-vacuity BASE HEAD TEST_FILE -- COMMAND [ARG...]` with a
command that selects the changed test. It accepts `cargo test` with a libtest
summary or a command that exits 1 when its assertion fails.
The command verifies that the file changed, runs the test at the committed head,
then copies that file into an isolated checkout of the base and runs the same command again.
Exit 0 means the test distinguishes the head from the base, exit 1 means it passes
on both, and exit 2 means the comparison is inconclusive. Pass `--mutation` before
a controlled mutation commit to compare the same test even when that commit
changes only the production code.

For a native writer verdict, finish each finding with ` - ENTRY POINT path:line`
and cite the caller or command that triggers the behavior. A malformed or missing
entry point causes the verdict to be rejected.
An ACCEPT needs changed-file evidence. A change request needs at least one
unquoted finding. It can cite a defect outside the diff.

## Attended fix handoff

Run `plangraph review publish-seat --state PATH --run-id ID --head SHA --out PATH`
for each completed seat. The command reads the saved run's final answer, verifies
the exact head and terminal verdict, then writes the private artifact atomically.
Every unquoted `HEAD:` declaration must contain only the candidate SHA, including
declarations formatted in Markdown with bold labels or list markers.
The last line must be `VERDICT: ACCEPT`, `VERDICT: PASS`,
`VERDICT: REQUEST_CHANGES`, or `VERDICT: REJECT`.
An exit status of 1 is accepted for a completed seat with a negative verdict.
Its JSON receipt includes the canonical `path`, `bytes`, `sha256`, `run_id`,
`head`, and `verdict`.

Run `plangraph review collect-fix --manifest PATH --out PATH` with a JSON object
containing the candidate `head` and ordered `seats`. Each seat has an `id`, the
expected canonical `path`, and its `receipt` object or `null` while pending.
The collector lists failed slot IDs under `failed` on exit 1. Replace only those
receipts and retry the same manifest. Exit 2 indicates an invalid manifest or an
I/O failure at publication. Artifact path lookup failures include the underlying
filesystem error. Exit 0 reports `PASS` when every verified seat
accepts, or `REQUEST_CHANGES` with the path of the single fix brief. Each output's
parent directory must already exist.
