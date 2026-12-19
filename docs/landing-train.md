# Landing train tools and keeper closes

Use the [pull request and merge queue flow](../AGENTS.md#branches-and-landing) for new work.
The train flow is retired. The builder, publication and recovery sections below document the
legacy tools for reading existing train artifacts. Continue to use
[`land-train finish`](#close-a-landed-train) for keeper closes after rollout.

`plangraph land-train build` builds one landing train from the READY parts the registrar hands it
(rust/plangraph-cli/src/land: `registrar`, `train`, `build`, `git`, `cli`). No model turn is involved.

The local Windows replay reads the candidate workflow through `pg-spawnd windows-ci-commands`.
It replays the cargo test steps from both Windows jobs when both are present, including the
`plangraph-cli` setup contract in the spawner job. It refuses empty legs, malformed
steps, and Cargo arguments that require quoting in the remote PowerShell script.

- **Registrar rules** (`registrar.rs`): every observed head is pinned under `land/seen/<pr>/<head>`, a READY head also
  under `land/ready/<pr>/<head>`. A pull request whose base ref is another open pull request's head branch is its child:
  it registers only while its head contains the parent's READY head (`behind_parent` otherwise) and carries no commit of an
  earlier parent head (`superseded_parent_history`). A child of a landed parent registers as a bottom part on the landed
  head. A head already in the landing base is `contained`. The entry-predicate conditions (`imported_history`,
  `undeclared_dependency`, `shared_history`, `.gitattributes`) belong to the part-entry checks, not to this code.
- **Closure** (`train.rs`): a part enters only after its parent with exactly the registered head, or when that head is in the
  train base. A part left out takes its descendants with it. A stack above the cap enters as a prefix; the rest is left out as
  `cap`, a failed merge as `conflict`, a part below a left-out part as `descendant`. Conflicts are not resolved here.
- **Manifest** (`build.rs`): base, parts in stack order with their own-commit digest, dependency graph, Git version, the merge
  attributes used, the merge commit and review receipt of each part, every READY head left out with its reason. The READY
  snapshot names the previously checked seat as `receipt: {run_id, head}`. The builder checks the review on its exact part head.
  Replay checks that the manifest carries the receipt from the independently supplied READY snapshot. Merges run in a private shared
  clone with no user, system or repository configuration and no `info/attributes`; attributes come only from the recorded file.
- **Verification** (`verify_manifest`, `verify_result`): the registered head and parent of every part, the whole first-parent
  chain (one merge per part with exactly the two expected parents), a clean replay of every merge under the recorded inputs, and
  the exact set of introduced commits. A build result must account for every part of its snapshot; a `conflict` is repeated at
  the prefix the verifier derives, a `descendant` is proven from the dependencies.
- **Freeze** (`check_freeze`): the build opens with policy version, base and grant digest; the freeze must carry the same three
  and the same full selection.
- **No train on a red main**: `build` asks `plangraph main-state` first and refuses with `main_red`, `main_pending`,
  `state_unknown` or `ref_not_forward_only`.

- **Resolution by request** (`resolve.rs`, conflict note V12 to V15): the append rules of the keeper's resolve events as
  a state machine. A request (unique per build position, deadline 30 minutes) has at most one open submission; a
  correction from the batch's recorded writer before the deadline names the open one and supersedes it, and a superseded
  submission can no longer be secured, rejected or adopted; a carry never supersedes and is refused while one is open.
  Every append has an idempotency key stored per (principal, repository, verb) with its canonical payload: a repeat returns
  the first result, the same key with another payload is `key_reuse`. `replay` applies a recorded log by the same rules.
  A conflicting part whose request has an adopted result (parents exactly the prefix and the part head, no protected path
  touched) is merged by that commit and listed in the manifest as `resolution {part, submission, commit}` instead of
  being left out; `verify_manifest_with` requires the adopted result of the freeze's build and a replay that conflicts.

`plangraph land-train build` reads main for the repository of the `--repo` checkout and builds only when the tip it read
is the `--base`; it writes the build record (`<name>.open.json`: policy version, base, `--grant-digest`,
`--snapshot-position`) before the first merge, verifies manifest and result, and publishes the branch only after that.
Adopted resolutions come from the replay of `--resolution-log`, bound to the build and to the part's position in the
snapshot order. `plangraph land-train verify` repeats the proof with `--manifest`, `--parts` (the selection the verifier
recomputed), `--open`, `--freeze` and `--result`.

Pass `build --accept-dir DIR` the launcher's review answers. The build requires a completed
`VERDICT: ACCEPT` with `FILES READ:` and one full `HEAD:` for each receipt. A run belongs to exactly
one answer across the directory, including answers on older heads. Unreadable answers refuse the
check. Single seats use the [train part rules](spawner-reliability.md#train-part-single-seat-rules) in the
review route policy. Set `PLANGRAPH_ROUTE_POLICY` to load a replacement policy at runtime.
The gate refuses a missing file or a policy without `_train_part_single_seat`. Use
`--single-seat LEGS` with an approved list of exact leg IDs to override the policy.
The two required OpenCode legs can qualify together on distinct runs at the
same head. The manifest's `review_rules` maps each merged part's PR number to its
admitting entry. The build prints each review run and answer filename.
The train orders a replayed part after its registered parent when both are selected.
Joined checks fetch only a valid alpha or train branch ref, and push checks inspect
the pinned candidate tree for the lane gate policy.

To combine waiting trains, pass `build --combine MANIFESTS.json` with a JSON array of their manifests
and `--parts` with the current READY selection. The selection must match the union of source parts,
including their heads, parents, and review receipts. Source membership follows each part's
actual merge parent, including a replayed head recorded by the source train. The builder replays the union on current main
and publishes a fresh branch only if every part fits. The build reserves its own artifacts and hold
ref. A failed build leaves other builds' refs and artifacts in place. Push the combined branch through the regular
train push and CI path.

`verify --delta-out FILE` exports a replay artifact with the frozen base, train head, policy and each merge's
parents, actual tree and replay tree. For an adopted resolution it includes the diff from Git's conflict
tree to the committed tree. Each standalone resolution carries its commit and first parent, patch,
and Writer and Harness attribution. `land-train review` takes the same proof inputs and `--item KEY`. It dispatches
the canonical artifact as a witnessed document review from a clean checkout of the train head.
Only authors of the train delta are excluded. Replay and writer attribution read the same pinned
Git objects with replacement refs disabled. A mechanical merge can have an empty exclusion set.
`land-train admit --item KEY --review-run ID` repeats the proof and
requires a passing gateway-witnessed review in the keeper mirror. The serving attempt must be from
outside the delta's writer families, and the run must match the exact train head and artifact prompt.

## Final merge body

The landing caller generates the body with `plangraph land-train merge-body --repo DIR --manifest FILE
--seat-records DIR [--review-runs FILE]`. Use the verified train manifest and the keeper's local spawner
record mirror. The command reads each part's own commit range and emits one `Plan-Item` per qualified
keeper key and one `Review-Run` per key and part head. A single-key part can use its READY receipt.
For a multi-key part, supply every key's run ID in the landing receipt's review-run mapping format,
for example `{"42":{"demo:A":"run-aaa","demo:B":"run-bbb"}}`. The keeper checks that each run
is a passing seat for that key and exact part head.

Immediately before merging, run the same command with `--check BODYFILE` and require exit status
zero. Pass that file as the forge's merge body with the subject supplied separately, and pin the
merge to the manifest's `train_sha`. The check refuses missing, unexpected, or duplicate citations
and identifies the affected trailer. It reads local Git objects and seat records.

## Deploy table and computed GO

The lander and Keeper use the same Rust GO parser. Keeper requires a verifiable
statement from the configured local binary before using a GO row to authorize
a close. See [Keeper merge refresh readback](keeper-operations.md#merge-refresh-readback).
The fleet helper sets that parser path to the binary built for the CI checkout.

`plangraph land-train deploy-plan --repo DIR --manifest FILE --authorized-hosts A,B --probe-cmd CMD
[--declared FILE] [--blockers-out FILE]` classifies paths across the train and assigns each family to the
parts that touch it, including replay commits and merge resolutions. The accepted writer range supplies
each replayed part's item keys and `Deploy:` trailers. Hosts come from the `Deploy-Hosts:` of the
part's items (`--declared`, item key to hosts), else the `Deploy:` trailers of its commits, and each must be
authorized. `CMD HOST FAMILY` is the host install dry run: exit 0 with no output passes, and it prints one
`MISSING binary|file|env|path NAME` line per absent thing. The command prints `deploy: unit@host, ...` for
the GO-REQ (only passing targets) and one `blocker` line per refused target; `--blockers-out` writes a
`pg define` file with a blocker item for each. When a train raises the keeper Postgres schema version (`schema_pg.py MIGRATIONS`), the line also carries `MIGRATION <version>` and `keeper deploy: plangraph keeper-restart CHECKOUT KEEPER_CONFIG MIGRATION_DSN_FILE, never a plain restart`, computed by the shared AST reader (`schema_pg.registry_version`) via `plangraph land-train keeper-schema`.

The planner prints `deploy plan sha256 DIGEST` for the compact JSON plan. With `--probe hosts --hosts FILE`,
remote Linux steps use a Bash login shell. The digest covers target order, part attribution, item keys,
blockers and skipped families. Use `--plan-out FILE` to retain the proposal. Settlement previews reuse
the plan saved alongside the landed revision's state and report a missing plan when that state exists.
The state and the plan digest are local records.

The deploy CLI refuses apply until protected GO evidence binds the plan and the
landed commit is reachable from `origin/main`. The deploy runner reads every unit
before the install (`{"is_active":"absent"}` for one not installed yet; a failed read stops that
target first), installs it (printing the invocation it started), reads one run and writes the keeper `deploy`
rows only after that run is proven. A oneshot needs `result=success`, an exit time (to the microsecond, written
to the row as RFC 3339) after the landed head and the one shown before, not after the clock, and an active
`.timer`; any other service needs `active` with `result=success`. Both must show the invocation the install
started, which differs from the one shown before; a blank id is no id, and an already-running unit whose id could
not be read before proves no restart. A failed first run (or a row-write error) writes no row, switches off the
timers this attempt installed for the plan, saves the failure and any failed disable in one checkpoint, and
stops. The state belongs to one plan on one landed revision: another one's state, or one with entries and no plan,
is refused before any command; each saved (host, unit) pair must be a target of the current plan, is retried
first, and the run goes on only when they are off. Settlement wiring, GO binding and landed-path derivation are
other keeper items (`plangraph:TRAIN-SETTLE-RUNS-DEPLOY-APPLY`,
`plangraph:TRAIN-DEPLOY-DERIVE-LANDED-PATH-ATTRIBUTION`).

`plangraph land-train go-verify --evidence FILE` checks the evidence of a GO from protected sources
(repository ref, workflow run jobs, approvals, delta review, replay, main state). It is pinned to this
binary's `tests.yml` digest and job matrix, binds repository, pull request, base, head, tree, manifest,
run and attempt, and lists every refusal: `moved_head`, `stale_base`, `replay_mismatch`, `job_missing`,
`job_not_green`, `mixed_attempt`, `stale_attempt`, `workflow_unpinned`, `ci_unbound`, `approval_missing`,
`delta_missing`, `operator_path_unauthorized` (a gate path without a `Gate-Edit` grant for this head),
`migration_regressed`, `migration_missing` (a schema rise without a matching `MIGRATION <version>` on an approval for this head), and
`main_not_green`. On a remerged train, `verify --replay-out FILE` writes the verified
original base, train head, manifest file SHA-256 and the last replayed main commit (`main_in`).
GO accepts the original base only when the exact replay proves that the train contains both the
observed main tip and the matching pull-request base. On full-tier pull requests, `ci-gate` also runs `plangraph land-train require-migration` to refuse a schema-raising PR whose body omits `MIGRATION <version>`.

The `ci-gate` job uses the Rust verifier for landing evidence. The retired Python module evaluated
caller-supplied snapshots and had no production entry point.

### Collect GO evidence

`plangraph go-statement [--json]` reads one UTF-8 decision cell from standard input and writes
the selected GO statement as a JSON string, or `null` when the cell has no single GO ruling.
Keeper calls this command for decision cells containing uppercase `GO`. The train collector
and landing verifier use the same parser for timestamp prefixes and numbered rulings.
Keeper ignores a decision cell when the configured parser is unavailable or its reply is invalid.

For schema-raising batches, `merge_batch land --go-row FILE` uses `plangraph go-statement` to
read the GO for the exact PR and head. The Rust batch landing fixture puts the Cargo-built CLI
on `PATH` so it exercises this parser with an isolated home and forge.

`plangraph go-statement --document` reads an entire decisions log on standard input and
writes a JSON object keyed by canonical decision ID. It omits duplicate IDs and rows
without an unambiguous GO. Each record includes the selected statement, optional timestamp
prefix, GO-KEYS scope, optional PR number and repository qualifier, and the full GO-HEAD
when exactly one is present. An absent GO-KEYS block yields a null scope. A malformed block
yields an empty scope. A key ending in punctuation invalidates the block.

The Rust GO-row fixtures use the `plangraph` executable beside their Cargo test binaries.
For a local package-only test run, build it first with
`cargo build -p plangraph-cli --bin plangraph` from `rust/`.

### Publish a computed GO

Run the installed `plangraph land-train go-publish` with the train's verify
arguments, `--pr`, `--ci-run`, `--attempt`, `--data-repo`, `--accept-dir`,
`--item` and `--review-run`. The publisher checks the frozen READY receipts,
the open item keys, the accepted delta, and the exact full CI attempt from
live sources. It prints the proposed row by default. With `--apply yes`, it
publishes a row-only PR to the protected decisions branch, checks for evidence
changes before merging the row, and confirms the exact row on decisions main.

The row carries the repository, PR, effective base, head, tree, manifest
digest, CI run and attempt. The verifier refuses a computed row when any of
those bindings changes.

Run `plangraph land-train go-collect` with the proof arguments from `land-train verify` and
`--pr N --ci-run ID --attempt N --data-repo DIR --evidence-out FILE`. The repository comes from the
train checkout's origin. The data checkout supplies the decisions log at its forge's current main
commit. The collector fetches the pinned object if the local checkout lacks it and rechecks the
forge tip after reading. With `--item KEY --review-run ID`, the collector
checks the delta seat with the same verifier as `land-train admit`. Without a review run it records
the missing admission so failed or pending CI can still be inspected.

The collector reads the selected Actions attempt, paginates its jobs and deduplicates deliveries by
job ID. Conflicting outcomes or source identities stop collection. A successful full dispatch
checks out the exact branch head and supplies its tree. A historical full PR run still needs a
successful exact-attempt status by the trusted CI publisher. The file retains failed and pending
job conclusions. A final read checks the PR head, base, main tip and the run's latest attempt
before atomically publishing the evidence file. Reusing
the output path for the same attempt replaces the observation in place. Use a different output
path for each attempt retained for comparison.

`land-train go-verify --evidence FILE` consumes the result. Operator-class changes still need
head-bound grants. The collector leaves that field empty until a protected grant source is available.
The offline fixtures for PRs #1303 and #1304 cache the Actions job rows, tested-tree statuses and
workflow digests. Each snapshot stores the run, attempt and head once for its job rows. The fixtures
preserve historical run conclusions independently of today's workflow and matrix pins.

## Replan after a train lands

`land-train plan --main SHA --trains FILE` reads a JSON array of train observations in CI completion order
and prints JSON actions. A green train on the current main can land first. One stale running or green train
needs a remerge, several need one combined build, and a red train goes through the existing part split.
Each observation carries the train name, the main commit it contains (`main_in`), and its CI state.

Fetch main before running `land-train remerge --main SHA` with the branch and the same proof inputs as
`verify`. Give the replacement manifest a new `--out` path. The command checks the expected branch head
and fetched main, replays the merge, and records it for the train delta review. The original parts and
receipts are reused. Push the replacement head through the train hook, then obtain full CI and delta
acceptance for that head.

## Push a built train

The builder defaults to `land/train-NAME` and saves the ordered part heads in
Git's common directory. Use `plangraph land-train push --repo DIR --branch
land/train-NAME` to push to origin with the installed hook, the manifest and
fast preflight. The hook uses the installed `plangraph land-train check-chain` command on `PATH`.
The command holds a job lock per destination branch in Git's common directory, shared by linked
worktrees. A concurrent push of that branch returns `REFUSED push_in_flight <unit> <started>`.
The `.push-result` file beside the corresponding `.heads` manifest records the start time in Unix
seconds and the systemd unit or process ID. Read its `END ok` or `END failed` line for completion.
Push and replay use the same chain validator. It allows single-parent `Train N: resolve` and
`Train N: drop` commits with `Writer` and `Harness` trailers. The ordered
second parents must match the manifest, including merges later reverted by a drop. After the ordered
parts, a remerge can use a first-parent commit of main as its second parent. Use `Dropped-Part: <key>` and the canonical revert body to record
a dropped part.

Run a hand-started train resolver from its worktree with
`pg-spawnd hand-run -- PROGRAM [ARGS ...]`. Export `CARGO_TARGET_DIR` with the
host's configured shared target before launching it. The launcher validates
that setting before it starts the writer.

Use `--review` for a foreground review. For a detached user unit, add
`--unit NAME --result PATH` before `--`; review units also pass
`--review-output PATH`. Hand-run records the harness outcome in the host
lifecycle journal. The unit result records the child exit code and reports
a stuck-work alert for a failed child or empty review.

## Beta push admission

`plangraph land-train drive` records admission for a candidate selected to
land after verifying its frozen selection, replaying its Git history, and
checking the exact part reviews and full CI. Dispatch the Tests workflow on the
candidate's `land/train-*` branch before promotion to `beta` or `beta-2`.

The pre-push hook requires the recorded candidate SHA and part SHAs for both
beta refs. It rechecks published main, the current part PR heads, and every
required job in the latest successful full dispatch attempt for the candidate
head. Historical full PR runs can use their trusted `ci-full` tree witnesses.
The hook checks prior CI on the candidate branch and source receipts for newly
introduced jobs. A changed candidate needs new admission. A moved, closed, or
already landed part prevents promotion.

### New workflow jobs

A train that introduces a workflow job needs a green result for the job on
the last active part carrying the exact workflow blob. The proof uses the
original reviewed head, including after a main remerge or a replay of the
part. Run
`plangraph land-train check-chain` to see the source branch and the successful
Actions attempt and job IDs.

## Replay earlier CI failures

Before updating a train or an open PR whose previous Tests attempt failed, run
`plangraph land-train replay-prior-ci --repo . --branch BRANCH --head SHA`.
The receipt binds the candidate SHA, branch, attempt and failed job IDs to the
exact Rust and pytest cases replayed in a disposable checkout. The push hook
and train publication check the receipt against the latest forge evidence.
A cancelled or pending rerun leaves a preceding failed attempt in force.
If an attempt failed before any job failed, replay records that attempt with
an empty job list and checks earlier attempts for unresolved failures.

For Windows replay set `PLANGRAPH_CI_WINDOWS_HOST` to a native Windows registry
host with Plangraph and Rust installed. An unidentified failure refuses
admission. Retry a suspected flake with `gh run rerun RUN_ID --failed`.

## Close a landed train

`plangraph land-train finish --pr N --previous-main SHA --data-repo DIR [--repo DIR]
[--deploy host=H,unit=U[,is_active=active|installed]]... [--note TEXT] [--by TEXT] [--apply]`
(rust/plangraph-cli/src/land/finish.rs) closes the delivered items from a merged pull request after its rollout:

1. It reads the PR (merged into main), its head, its merge commit and the green `tests.yml` run of
   the head, and the `GO-KEYS`: the delivered `Plan-Item` keys of the head not in the previous main,
   read by the keeper's own `train_trailer_keys`. A legacy bare trailer alongside its qualified
   twin contributes only the qualified key. A surviving bare key without a twin refuses the close
   and names the commit to inspect.
2. It writes the GO row `GO #<pr> GO-HEAD <head> merged as <merge> (CI <run> green[; note])
   GO-KEYS [...]` with the next free `D-<n>` (the highest in the data repository's decisions log
   and changelog, plus one) and checks the cell with the keeper's `go-row check --repo --head
   --exclude <previous main>`, which must answer `accept`.
3. With `--apply` it commits the row and its changelog line on `land/d<n>-go-<pr>` in a temporary
   worktree of the data repository, opens the pull request (REST), waits for its checks
   (`--data-workflow`, default `router-tests.yml`) and merges it at the pushed commit. A data PR
   whose checks are not green stays open and nothing is closed.
4. It writes one deploy evidence row per key and `--deploy` (l1 role). It then runs
   `plangraph merge-close --project <project>` once with the system Keeper credentials.
   The pass reports closed and outstanding items using the standing merge-close decision.
   A failed evidence write is reported and the other writes go on. The close
   pass waits until every delivered key has its deployment evidence.

Run it again after any failure: it resumes and never writes a second row or decision id. A GO row
for the same PR and head already on the data main is reused (its cell is checked again); a pushed
`land/d<n>-go-<pr>` branch is merged through its open PR (or a new one) with its own D-id, unless
another row took that D-id on the data main meanwhile: then the row is written again with a fresh
D-id on a new branch and the stale PR is closed. Keys the keeper shows `done` or `cancelled` are
skipped.

For a rewritten project, set `PG_SCHEMA` and `PG_DSN` in the environment of
`land-train finish`, `land-train go-collect`, and `land-train keeper-schema --slug OWNER/NAME`.
The commands read the project's
[recorded commit aliases](KEEPER.md#read-commit-aliases-for-a-landing-rehearsal) to match recorded
GO heads for rehearsal. The collector keeps the literal head in the evidence,
and live approval requires that head to match the candidate exactly. Finish
and keeper-schema also resolve the local Git range. Finish queries hosted CI
using the head reported by the forge. `finish --apply` requires a literal GO
head that matches the forge and local history before it writes closure evidence.
Keep production history intact until the Keeper server's evidence and closure verifiers
also resolve the project map.

Without `--apply` it does every read and the `go-row check` and prints the row and what it would
write. The keeper commands come from `--keeper-router` / `--keeper-l1` or `PG_LAND_KEEPER_ROUTER` /
`PG_LAND_KEEPER_L1` (a command line split on spaces). Set `PG_URL` and the system
`PG_TOKEN_FILE` for the automatic close pass. The repositories come from their `origin`.

`merge_batch.py push` labels a new train PR into main `ci-full` through the REST labels endpoint
when it opens it (`gh pr edit --add-label` fails on repositories with classic project cards).
GitHub's merge queue selects the automatic full run through its `merge_group` event.
The batch commands use the installed `plangraph` on PATH for Keeper and rollout commands, with
`PLANGRAPH_BIN` as a fallback. A push can record the branch and PR when the journal CLI is
unavailable and prints a warning. Keeper-backed settlement still requires the journal.
The journal launch reports a missing landing CLI before interpreting the Keeper
reply. Base freshness and migration checks still run in that case.

With keeper landing configured, pass `merge_batch.py build --review-runs FILE` a JSON map of PR
numbers to item keys and keeper-bound run IDs, such as `{"42":{"demo:A":"run-aaa"}}`. Build checks
the proposed parts before creating its branch. Push repeats the check on the active parts before
pushing. The preflight lists unbound reviews, unmet item dependencies, a stale base and migration
errors together. It names any `MIGRATION <version>` required in the GO row. The landing journal
returns the keeper's reason and HTTP status on a refusal.

Native writer startup publishes its owner identity before workspace checks and
preserves cancellation recorded before the supervisor starts.
Settlement reuses a cooperative writer-stop receipt for the merge SHA named
in the receipt. When resuming against a different merge, the owner-local
agent checks containment and the writer's current head before recording a
new receipt. A writer with an active supervisor or surviving processes
reports `stopping` until the owner reaches a quiescent boundary.

## A red train

Changes to shared test execution or setup need a successful full Tests workflow on their
own head before `merge_batch.py build` admits them. The part table records the run ID.
If a runner-wide part causes a train CI failure, drop it for its next train after its own
CI passes, unless a single commit fixes it. Track pre-existing races as fixes on main.

See [recovering a train without a READY snapshot](landing-train/TRAIN-LEAVES-A-STUCK-BATCH-BEHIND.md#recovering-a-train-without-a-ready-snapshot).

`land::split` (rust/plangraph-cli/src/land/split.rs) plans the retries of a red train; every retry is a new frozen
candidate (rule 3.52 (8), D-6535).

- The failing test paths name the part to leave out first: it is evicted with the job log, the parts above it wait
  (they are not blamed), the rest freezes as the next candidate.
- Without a hint, independent stacks are split into two halves at the stack boundary that balances them best (halves may
  be uneven). One failing stack is cut at a dependency-closed prefix; its descendants are blocked until the prefix landed and
  its exact head is verified in main, then the remainder is rebuilt against the new main.
- Two halves that both pass alone: the first lands, the second is rebuilt, reviewed and runs full CI again against the new
  main; a red second run leaves it unmerged.
- An evicted part goes back to its own writer with the job log; a part evicted twice goes to routing.
- Train size: 4 parts at the start, plus one after a green train, halved after a red one, between 1 and 8 (used once
  bounded trains are authorized by the amendment of rules 3.39 and 3.63).

## Stage timeline and bottleneck report

`plangraph land-timeline record|report` (rust/plangraph-cli/src/land/timeline.rs) keeps one append-only row per stage of a
batch or train (fast checks, push gate per stage, CI per job from the GitHub job list, review, GO request, merge, host sync):
subject, head, host, start, end, result. `report --last N` prints, per train, the wall time from writer done to merge, the
critical path (parallel jobs count once), idle time between stages and the bottleneck stage, then the stage with the most
critical-path time over the last N trains. The rows live in a JSON-lines ledger under the plangraph state directory; moving
them into a keeper table needs a keeper schema step that is not part of this change.

## Cutting a plain branch

    plangraph land-train cut --repo DIR --base REV --branch NAME --commits A,B

List source commits in pick order. The cutter resolves all input revisions once and checks every source against
the base's pinned policy before the first pick. It replays the commits in a private clone, removes cherry-pick
markers and writes the full source IDs as Picked-From trailers. The same pinned gate verifies the picked range.
The cutter then imports the verified objects and creates the branch in a create-only transaction. A competing
branch or symbolic ref wins if it appears before publication. The caller's current checkout stays in place.
An input failure during commit rewriting returns a cut error before publication.

Cut refuses duplicate flags and records the parsed branch, base, duration and outcome in site-commands.jsonl.
The command accepts plain ranges. Until the grant-record producer lands, an operator cuts gate-path or
Gate-Edit ranges by hand.

## Checking a hand-cut range

`plangraph land-train cut-check --repo DIR --base REV --head REV` (rust/plangraph-cli/src/land/cut_gate.rs) is read-only: it
resolves both revisions once to full commit ids and works in one private scratch checkout of the head, so the caller's checkout
and refs are not touched. The gate is `tools/ci_commit_gate.py` of the base commit, as CI reads it; no flag names another. Both
Python runs (the loader of the gate's own rules and the gate itself) run isolated (`-I`) under one sanitized Git environment: no
`GIT_*` override, no replacement refs, no user, system or host attributes (the checkout's tracked ones stay), no CI event file.

Every commit of `base..head` is refused before the gate runs when it carries a `(cherry picked from commit ...)` line (recut
by hand without `-x`), a `Gate-Edit:` line anywhere in its message (also where git's trailer parser misses it; lines are split
like the gate's Python `splitlines()`, so CR, FF, U+2028 and others count) or a protected path. A protected path is one of the
pinned gate's `GATE_PATHS` (matched by that script's own Python `fnmatch`, so there is no second matcher) or one of the GO
verifier's operator-class paths (`go_verify.rs`, for example `deploy/ci-watch/matrix.toml`); the two refusals are worded
separately. Paths are read NUL-delimited with renames split into a delete and an add, so a rename away from a protected path is
seen; for a merge they are read against every parent, except that a two-parent merge with replay evidence in the pinned gate
(`_merge_edit_evidence`) lists only what the merge edited itself, so a clean merge of a protected change from the base is not an
edit while a conflict resolved by keeping one parent is. The pinned gate then runs on the same range as the backstop.
`--grants` and `--gate-edits` are refused with `grants are not accepted yet: LAND-CUT-GRANT-RECORD-PRODUCER`: a router-issued
grant record is a separate slice, and until it lands an operator cuts a gate-path or `Gate-Edit` range by hand.

## Checking a batch on the train head

`plangraph land-train join-check --repo DIR --train-head REV --batch-base REV --batch-head REV`
(`rust/plangraph-cli/src/land/join_check.rs`) is read-only. It requires the batch base to be an ancestor of the batch
head, rejects empty ranges and merge commits, and cherry-picks the linear batch without `-x` onto the train head
in a private shared scratch checkout (`git::Checkout::new`, never adopted and removed on return so the caller's refs, index and working tree
stay untouched). Picks whose patch makes no change against the train head (already applied upstream or initially empty)
are dropped with `cherry-pick --skip`; a conflict aborts the pick and refuses naming the sorted unmerged files.

When the replay succeeds, the entry selector runs from a separate scratch checkout of the train-head object
with `cut_gate::pin_env`. It uses the train's Rust `plangraph ci entry-set` when present, or its historical
`tools/ci_select.py entry-set` under isolated Python (`-I -B`). After either selector succeeds, the join command
prints `join ok` and notes that the scratch head is discarded. When a selector fails, the join command reports
the exact batch base, batch head and train head, followed by up to 40 lines from the end of combined output.
The joined regression inventory runs the Rust pre-push fixtures with the built CLI, including missing-preflight and refusal logging checks.

## Documentation writeback

After verifying the landed train, settlement prepares its documentation writeback on
`land/docs-fold-<PR>` when the train added foldable item fragments. The commit is based
on the verified merge and contains the folded references and the corresponding fragment
deletions. Retrying reuses the commit if its parent and tree match. Fragments that exceed
a reference's line budget or conflict with an existing block stay in place and are reported.

The branch is local. Publish and land the writeback through the existing approval and
protected-main path. If main has advanced, use the normal train admission checks against
the new base. Settlement reports direct reference edits in the original train range. To
repeat the query, run `plangraph land-train fold-docs --repo-dir DIR --measure BASE..MERGE`
with the frozen base and the verified merge so the writeback itself is outside the range.

Settlement runs the documentation policy over that same landed range and prints the remaining coverage inventory count. It files one Keeper task per missing mapped update, keyed by the range and rule, with the commits that touched the source. The task description stays within Keeper's 2,000-character limit and lists as many complete touching commit IDs as fit, with the count of any remaining IDs. A rejected task leaves the other gaps eligible for delivery. Retries reuse existing task keys. The audit also lists Markdown citations to paths removed in the range and to Rust or Python declarations cited as `path::symbol` that the landed change removed.

## Rollout evidence, attribution and telemetry
B6 journals the timer hold and backups under the train head before landing.
After settlement, bind the rollout to the verified landed revision. The verify
step checks the actual merge parents or the fast-forward ancestry and compares
`origin/main` with that revision. Post-merge authorization names the landed
revision while the journal continues to use the train head. On resume, legacy
post-merge rows are bound only after checking the settled main tip and the
landed revision's run token.
Set `PG_LAND_ROLLOUT_HANDOFF` or pass `--rollout-handoff FILE` to
`land-train deploy-train` to run B6 merge verification before deployment.
The JSON handoff names the absolute `journal` path and the three `hosts` in
controller, builder, and workstation order. Apply also needs a protected
`token` for the landed revision. Dry run previews the step without writing
the journal.



Each `plangraph land-train` rollout command (`deploy-plan`, `deploy-apply`, `deploy-host`,
`deploy-train`, `finish`) and `plangraph landing verify-hosts` records one JSON telemetry
line in `<state>/site-commands.jsonl` and enqueues a `train-deploy-failed` watchdog alert
for routing when it returns an error. Binary release verification accepts both receipt
schema 1 (`binaries.<name> = sha256`) and schema 2 (`binaries.<name>.sha256`), and
`deploy-plan` / `deploy-apply` emit a `no-deploy <key>` line for every landed `Plan-Item`
whose files do not ship in a deployed unit or binary. When `PG_LANDING_HOSTS` or
`PG_LAND_DEPLOY_HOSTS` is unset, host registry lookup falls back to the site config's
`paths.hosts` (`~/.config/plangraph/hosts.json` by default).

The tests workflow reports affected checks on the pull request's `ci-gate`.
The merge group receives a separate `ci-gate` for the full suite before GitHub
lands it. A manual dispatch can also run the full suite. Native batch
publication requests `land-part` when opening its draft PR.

### Legacy train timer

Run `plangraph land-train tick --repo DIR --config FILE` periodically from the landing
owner's checkout. The JSON configuration sets `mode` to `off`, `shadow`, or `apply`.
It also names the registrar's `parts` JSON file, `accept_dir`, and the train artifact
directory `out`, and carries the build's `grant_digest` and `snapshot_position`. Pass
`single_seat`, `attributes` (Git attributes text), and `protected` when the build
uses those settings. Use absolute paths for scheduled invocations. Each READY row
has `part` and `accepted_at` (epoch seconds from the registrar's acceptance).
The train reader discovers native heads in the shared and host-scoped run directories
under local Plangraph state. Native replay requires passing writer checks and a counted
review for the exact head before moving beta or publishing a computed GO for main.
When the launcher records an empty review route, the writer's exact passing checks
can still qualify a candidate for CI. The beta cut, beta push admission, and
computed GO refuse a part whose only receipt is the writer's checks.

Apply ticks bring published alpha up to main before the CI decision for the
next train. Catch-up keeps locally integrated heads when they extend published
alpha, checks patch equivalence on each conflicted path, and
preserves unrelated main changes. See [main catch-up on landing ticks](landing-train/ALPHA-GATHERS-EVERY-WRITER-HEAD-BY-CODE.md#main-catch-up-on-landing-ticks).

Writer intake publishes the exact Git merge result from the fetched alpha
history. See [alpha intake](landing-train/ALPHA-GATHERS-EVERY-WRITER-HEAD-BY-CODE.md#alpha-intake).

The tick checks main and closes a selection when three uncovered parts are ready
or the oldest has waited an hour. It also combines multiple open trains even
when no new parts are ready. The selection takes up to five new parts in
registrar order. The complete replacement includes every part of every open
same-repository `land/train-*` PR. Repository names match case-insensitively.
Keep each source's manifest in `out`, named
after the branch suffix. The validator rechecks each source head, the counted
part reviews and the complete replacement before publication.

Shadow mode prints the closing plan, including saved recovery plans. Apply mode publishes one replacement PR,
and closes the source PRs with a pointer to the verified replacement head. The
replacement's opening event starts full CI through the train branch rule.
The Git common directory holds the tick lock and the pending
publication journal. A retry recovers the published branch or PR at its exact
head. If a source or main moves while publication is pending, the journal keeps
the selection for the landing owner to diagnose.
Parallel admission and the tick prefer native heads with valid writer receipts.
Legacy parts remain eligible when no native receipt binds.

Set `PG_LAND_TICK_REPO` and `PG_LAND_TICK_CONFIG` in
`~/.config/plangraph/land-train-tick.env` to run the timer each minute. The JSON
mode controls whether it reports or applies its plan. A [computed-GO request](computed-go-landing.md)
can verify a published GO in shadow mode or call the guarded land command.

In apply mode the tick observes red Tests attempts on its exact open train
heads. If each failed target has one owner, it parks the implicated batch heads
and their dependent stacks. It replays the retained selection, runs the failed
targets and the required push policy checks, then opens one replacement PR
for full CI. The retired PR and the tick outcome identify the dropped batches
and their Plan-Item keys. The saved replacement plan lets a restart resume
publication at the same head.

### Drive observed parallel trains

Run `plangraph land-train drive --repo DIR --request FILE` on the landing
checkout with the local branches and current `origin/main` fetched. The JSON
request supplies `trains` in CI completion order. Each train provides its
`branch`, exact CI `head`, `ci` observation in the format used by `plan`, and
paths for `manifest`, `open`, `freeze`, `parts`, and `result` artifacts. Include
`resolution_log` when replay uses adopted resolutions. The request also carries
`out`, `accept_dir`, `grant_digest`, and `snapshot_position`. Rebuilds use
`single_seat`, `attributes` text and `protected` paths when supplied.

Each invocation executes one transition. A landing handoff carries the tested head and replay proof
for the GO gate and requires [full host-suite evidence](spawner-seats.md#full-host-suite-evidence-for-integration) verified against the coordinator's saved delivery. A remerge advances the local
branch and gives the caller one new head for full CI and a remerge-diff review.
A combination or red-train split uses the regular builder and preserves the
original part receipts. The caller publishes remerges and any candidates emitted
without publication, then refreshes the request before the next invocation.
After confirming the combined replacement, the caller removes its superseded
source observations from the request. The executor shares the timer's repository
lock.

The optional `admission` object starts new trains when no observed train needs
a transition. It supplies the regular READY parts file as `ready`, and the
controller's currently free `free_hosts` and `free_runners` counts after
accounting for work already in progress. Native candidates use the tick's receipt check.
The tick excludes READY heads already reachable from main before considering receipts.
Candidates keep whole stacks and use paths disjoint from published trains and other candidates. A
green train parked while waiting for review releases its CI slot and keeps
its parts reserved while the train remains open. A
`test_parallel` result names the candidates the controller can start together.
Set `admission.publish` to open a train PR for each admitted candidate or split
replacement, and for the single replacement when waiting trains are combined.
The driver rechecks main and the READY heads before publishing. GitHub starts
full CI when each PR opens, and the result includes the PR numbers and exact
heads. Use the parallel driver when the one-train timer is off.

### Accepted heads waiting for landing

`plangraph land-train waiting --repo DIR` lists dated exact-head ACCEPT records
from the local native writer journal for the repository. It reports train
membership, draft PRs, the required context holding up a red PR, conflicts and
their paths when the local objects are available, pending gates, and missing
PRs. An accepted and green main-bound PR receives a merge question after
both conditions have held for more than an hour. The period begins at the
later of exact-head acceptance and the latest required check completion.
The same observation feeds the `pr.ready` oversight check.
Use `--format count` to get a single JSON number for the feeder's landing
backlog. The count excludes heads whose review evidence no longer qualifies.
When ancestry cannot be resolved, the line report starts with `INCOMPLETE`
and lists the heads it could classify. The count command returns an error
until the projection is complete.

The `alpha.intake` check also uses fresh host readiness and configured writer
caps. It reports a ready host with unused places after 30 minutes without a
run while another host is at its writer cap.

Provide `--accept-dir DIR` and optionally `--single-seat LEGS` to compare the
historical receipt with the current train seat policy. The oversight runner
takes the corresponding settings from `PG_LAND_ACCEPT_DIR` and
`PG_LAND_SINGLE_SEAT`. The oversight check and `review-queued` read the shipped
seat policy by default. `PLANGRAPH_ROUTE_POLICY` selects a local policy file.
When a historical ACCEPT no longer counts under the
current policy, `pr.ready` signals immediately and queues a fresh seat if the
owning writer run is available. Otherwise it stores one review request for
the repository, head and counting policy. Dispatch it with
`plangraph land-train review-queued --repo DIR --head SHA --accept-dir DIR`
with the same seat settings. Dispatch rechecks the head and seat policy.
A successful retry writes the exact-head joined review receipt under `--accept-dir`.
For an explicit follow-up to a prior verdict, pass its commit to
`plangraph review --previous-head SHA`. This refuses a head that introduces
no new commits before it schedules a seat.
A stale base or an error before seat dispatch keeps the request queued. An
unknown submission result stays on the request for inspection.
If an incomplete observation omits the requested head, the request stays
queued until its status can be established.
A green gate remains pending until the forge confirms the PR is mergeable.

## Rebuild a red train

Run `plangraph land-train attribute-failure` with the frozen build's
`--manifest`, `--repo`, Tests `--run` ID and `--attempt` number. Supply the new
build's `--base`, `--name`, unused `--parts` output path, `--accept-dir`,
`--grant-digest` and `--snapshot-position`. Supply the original
`--resolution-log` for a train with adopted conflict resolutions.

The command checks the train replay and reads the failed jobs of that exact
attempt. It checks the CI Watch ledger for the same named test on each part's
frozen PR head and checks which part exclusively changed the pytest or Rust
integration test file. It reads Cargo package names from the failed train's
committed manifests.
When the evidence identifies the same single part for every failure, the
command prints that part number and writes the remaining parts and their
original replay bases to `--parts`. The printed build command uses the new
base and selection and goes through the normal admission checks. Missing or
conflicting evidence leaves the selection unwritten. If all parts depend on
the implicated part, there is no independent train to build.

## Check the fleet before landing

When the current landing base tracks `deploy/manifest.toml`, the landing step
runs `plangraph land-train deploy-guard --repo DIR --base SHA --refresh yes`
before either a merge or a tested fast-forward. The base supplies the release
pins and dated exceptions. An overdue deployment entry or a missing response
from an expected host refuses the landing. The verdict uses this refresh's
ledger responses. The command updates the fleet cache after judging them.

For an inspection of the existing cache, omit `--refresh` or pass
`--refresh no`. Supply `--hosts FILE` and `--deploy-ledgers DIR` to read a
specific registry and ledger directory.

For the retired intake path, see [alpha intake](landing-train/ALPHA-GATHERS-EVERY-WRITER-HEAD-BY-CODE.md) for automatic writer integration.
For the retired candidate path, see [accepted-only beta candidates](landing-train/TRAIN-LEAVES-A-STUCK-BATCH-BEHIND.md) for writer range replay and the adaptive cap.
Parallel admission applies the same cap to READY stack prefixes. Red recovery parks the exact failing part head with its receipt, named CI failures and original writer run when that owner is known. The driver retires a red train observation after publishing its replacement candidates.
The build-host check runs recorded failures before the fixed regression inventory and affected checks.
See [joined preflight](landing-train/CI-TRAIN-REDS-FOUND-BEFORE-CI.md) for replay selection and host requirements.
The inventory includes the Rust and Temporal setup fixtures and a Windows cross-check.

`land-train fold-docs` prepares its disposable checkout in the repository's
managed `trains` directory on hosts with a configured work root.
The CI selector's Rust input scan runs as part of the Rust tests.

The Windows replay parser reads the candidate workflow's Windows Rust jobs in
workflow order. It accepts literal Cargo test commands and rejects malformed
arguments before the caller constructs a PowerShell invocation.
The spawner command uses the worker-core parser for both Windows job layouts.
