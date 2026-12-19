# Contributing

Run `python3 tools/preflight.py --base origin/main --head HEAD` before pushing: it blocks on scrub, CI policy (including commit trailers), changed-crate Rust checks, and affected tests, in that order. Each family ends with a timed
PASS/FAIL/SKIP/INFRA summary; failed checks with HTTP 5xx output in any family (including policy) are inferred as INFRA and retried once; persistent INFRA exits 3, other failures exit 1. The Rust step prints `CARGO_TARGET_DIR` (or its default
`rust/target`) before running Cargo. pg-spawnd CLI integration tests reuse Cargo's executable unless `CARGO_TARGET_DIR` (or `CARGO_BUILD_TARGET_DIR`) points outside the checkout. For that shared case they build into `<shared
target>/cli-tests/<checkout path hash>`, so another checkout cannot replace their CLI and extra output stays under the shared cap. Preflight pins Cargo to `PLANGRAPH_CARGO_TARGET_DIR` (default `~/.cache/plangraph/cargo-target`), disables incremental
builds and holds the shared cleanup lease. Cached policy reuse tries once. Builds wait up to five seconds for the lease and check the cache cap before and after Cargo. Keep the configured shared target. See [disk limits and
cleanup](docs/operations/spawner-disk-admission.md). For md-sync changes, use a temporary `XDG_STATE_HOME` when testing repeated syncs so the invalid-row diagnostics ledger starts empty. md-sync screens closes using verified deploy evidence from the
snapshot's current item epoch. Moving an open item into review advances its epoch, so the importer holds its close until the next import if it needs deploy proof. Keeper checks the latest landing when it applies a close.

On Linux, preflight calls `pg-spawnd host post-run-cargo` after all checks
finish and the build leases have been released. Older pg-spawnd installs
skip this extra trim until upgraded. The helper trims idle
build entries first and can reclaim an identified debug profile if the
shared target still exceeds its cap.

Rust packages outside the `rust/` workspace (including `rust/worker`) run through
their owning `Cargo.toml` with `--manifest-path`, including excluded packages
without a `[workspace]` table. Worker tests use `--lib --bins` to stay offline.

Small checks have a 60-second timeout; cargo clippy/test have 600 seconds each and
file-only affected preflight has 420 seconds (`TEST_TIMEOUT`) for selection and pytest together. Preflight sizes pytest-xdist from the host using half the cores, at most one worker per 2 GiB of available memory, and between 2 and 16 workers. If available memory cannot be read, preflight uses the core count alone. `PREFLIGHT_TEST_WORKERS` overrides the count. A timeout reports the step, deadline, and selected test count. A scrub FAIL skips the test step (summary line `SKIP tests`). The hook has no additional overall preflight bound.

A local selection for a change under `src/plangraph/spawner/`, `planner/` or `routing_support/` is not cut to `LOCAL_TEST_LIMIT` (preflight passes `--keep-local-bound` to keep its fixed deadline). A timed-out affected step on a host at or above 0.7 load per CPU also prints a `{"reason": "host_busy"}` line; `plangraph fast-checks --dispatch` places a command on the least loaded eligible host and retries that reason once elsewhere.

When the local affected selection includes the fleet projection tests, the selector
builds `pg-spawnd` from the selected checkout before pytest starts.
`tools/pgtest.py` runs the bounded test subprocess and handles process-tree
cleanup when it times out. Preflight chooses the deadline and reports failures.
On Linux, `tools/pgtest.py` and the full run in `tools/measure-test-speed.sh`
pass `--collect` to `systemd-run` so failed transient test scopes are unloaded
after their processes exit.
When preflight selects `tests/test_hooks_prepush_paths.py`, it builds and stages one `plangraph` CLI before the 420-second step and shares it with pytest workers through `PLANGRAPH_TEST_CLI`.
Direct pytest and selector runs build once per session when the variable is unset. Set it to a prebuilt executable's path to reuse a build.

`tools/fleet-msg`, `tools/fleet-msg.cmd` and `tools/fleet-msg.ps1` forward `ack`, `status` and `unanswered` to the Rust `fleet-msg` subcommand via `PLANGRAPH_BIN` (default `plangraph` on PATH). PowerShell exits 127 if the binary is missing. Send and read use the Python client. `tools/seat_verdict.py` maintains family regex parity with `src/plangraph/review/family.py` (including `subq`).
Run `PYTHONPATH=src python3 -m pytest -q tests/test_fleet_msg_ack.py::test_sqlite_upgrade_preserves_ambiguous_rows` to verify that historical rows stay unconfirmed until the addressee acknowledges. For the loopback test, select `tests/test_fleet_msg_ack.py::test_cli_ack_status_and_unanswered`. It uses `PLANGRAPH_BIN`, then `PLANGRAPH_TEST_CLI`, and otherwise builds the CLI with the shared pytest fixture.

The Rust step bound is `max(600, planned test binaries x 15)` seconds times `1 + load/cores`, capped at 3600 (`rust_bound`), and a timeout names the test binary that was running. `CARGO_BUILD_JOBS` follows the free cores (cores minus load, floor 4) unless it is set. `cargo test` runs with `--no-fail-fast`, the Rust family runs every cargo check, and the Python tests still run after a Rust failure, so one pass lists every failing Rust test (`failing test:` lines) and every Python failure. The affected-test selector takes `--parts-union` (preflight passes it): a pushed batch or train selects the tests of every part's changed files. Standalone preflight uses the train and base first-parent histories to find the range.

The affected-test selector can also run changed or added `tests/test_keeper_*.py`
files on PostgreSQL. The disposable cluster uses a private Unix socket with TCP
disabled and discovers `initdb`, `pg_ctl`, and `createdb` via `PG_BIN`, `PATH`, or
system install directories. Set `PLANGRAPH_TEST_PG_DSN` only for an authorized,
isolated test database, with an explicit host and database. The selected Python
interpreter imports `psycopg` and runs `SELECT 1` before pytest. Missing optional
prerequisites and batches with no executed tests report `keeper-postgres: SKIPPED`.
`KEEPER_POSTGRES` records the outcome with the exact clean checkout SHA or `workspace`.
The landing and affected-test runners use the `plangraph postgres-test-source`
classifier. Its import heuristic leaves SQLite-only tests in the general suite.

Keeper tests insert many rows with `World.execute_many`; `tests/test_keeper_tests_lint.py` refuses `w.conn.executemany`.

The pre-push hook runs no tests. Lane pushes run the public scrub, commit gate, and fast-checks stamp gate.
After `plangraph fast-checks --owned-worktree` reports green for the exact head, run the brief's `PUSH:` command once.
Owned checks verify the reserved checkout's Git identity, detached HEAD and clean tree before and after execution. An existing checkout at a Cargo slot's source path must have been registered by fast checks before it can be refreshed.
A Cargo preparation timeout emits `stage="cargo_prepare"` and `tests_started=0`
with the busy outcome (exit 75). An affected-test timeout on a loaded host uses
the host-busy outcome (exit 76). The native writer can retry the same head
after either outcome.
Fast checks report Cargo lease, cache, compile and harness observations as `FAST-CHECK-PHASE` rows. Compiler preparation runs under the selected lease. A preparation timeout exits busy before a test starts.
On a compiler error during preparation, `FAST-CHECK-COMPILE` reports zero test starts and the result of one matching compilation on the bound base. The owned check saves this record alongside the head's receipt.
For steps that need pytest, fast checks probe the current checkout's virtualenv, the primary checkout's virtualenv, `PLANGRAPH_PYTHON`, and the first Python on PATH in that order. The probe runs `python -I -m pytest --version` with checkout configuration, third-party plugins, and conftest files disabled. The log names the selected interpreter.
Before offering a landing head, run `plangraph fast-checks --owned-worktree --lane` at that head. It pins `origin/main` (or the supplied `--base`) to one commit and checks each introduced commit in order. Each receipt records the pinned base and the formatting, whole-workspace Clippy and document headroom commands with their results and timings. Queue admission requires receipts against current main. Lane mode starts no test process.
Owned affected-check receipts include the checked-out tree. The file-size gate evaluates the committed candidate before the Cargo steps.
`plangraph fast-checks --push-lane <head-sha> refs/heads/lane/NAME` verifies the shared receipt and sends both object IDs atomically.
The lane update must fast-forward. Git updates the designated receipt ref only if the advertised receipt ID still matches.
In a reader clone, run `plangraph fast-checks --stamp-green <head-sha> --fetch-lane refs/heads/lane/NAME`.
It fetches both refs from origin and validates the pair against the full head SHA in isolated refs.

A train push runs `preflight --lane` (scrub, commit policy, file size and document headroom, new-code language, changelog/docs-map, skill rule lint, and logged formatting and lints on the shared target for affected Rust crates). Affected Rust tests and pytest run in CI, or on a build host for a fast-checks receipt. For local train fixes, use the [bounded selector](docs/TESTING.md); the Bash guard rejects whole-tree pytest on lane and train branches. A lane push is a branch head outside `main` and `phase/*`. Phase pushes keep file-only affected preflight. A direct push to `main` or a tag keeps the full preflight. Use `plangraph land-train push --repo DIR --branch land/train-NAME` for a built train. The wrapper passes the builder's ordered part-head manifest through `PLANGRAPH_TRAIN_MANIFEST` and runs fast preflight through the installed hook. The hook uses `plangraph land-train check-chain` on `PATH` to check that each two-parent merge above the merge-base with `origin/main` matches the manifest in order. Replay verification uses the same validator and binds standalone resolver diffs and attribution to the review artifact. Single-parent `Train N: resolve` and `Train N: drop` commits require `Writer` and `Harness` trailers. The first push uses the manifest check. Subsequent pushes also check the existing PR's folded parts against foreign open PRs. Scrub and commit policy still run.

Before assembling a train, `merge_batch build` reads the native spawner records on the writer host (`PLANGRAPH_SPAWN_STATE/runs`, or the normal spawner state directory). Each part needs recorded review ACCEPT by a family outside the writers and a passed fast-checks stamp, both for the exact PR head. The builder stores the writer run ID with the part. The train's CI covers the combined candidate. The [CI selection and full-run reuse](#ci-selection-and-full-run-reuse) rules govern GitHub workflow selection. `merge_batch push --ci-run` (and `tools/ci_select.py part-cost`) appends timing for available part Tests runs and the candidate run to `part-cost.jsonl`. `pg-policy --part-entry BASE HEAD PARENT|- [OTHER...]` refuses imported history, undeclared dependencies and shared commits, and build evaluates it against all open pull request heads. A history-predicate refusal stops the build unless `--force-set`. Missing writer evidence, failed replay requirements, and bare Plan-Item keys without a qualified twin drop the affected part and its descendants even with `--force-set`. Build reports each drop, records the reason in train state, and continues with the eligible parts. `.gitattributes`, at any depth, is a gate path that needs a `Gate-Edit` trailer. So is `rust/plangraph-cli/src/land/go_verify.rs`, the verifier of a computed GO; the `ci-gate` job runs `land-train go-verify --evidence` once an evidence file exists, and `tools/gate_wiring_check.py` refuses removing or loosening that step even with a `Gate-Edit`.

`tools/merge_batch.py push` runs the Windows tests of the batch head before it pushes: when CI would run the Windows job (a full run or any affected selection that includes Rust, including some Python-only changes) and `PLANGRAPH_WINDOWS_HOST` names the native Windows ssh host (ws-build), it sends the head as a git bundle, clones it into a disposable directory with its own capped cargo target, runs the `cargo test` commands of the `rust-windows` job of `tests.yml` (parsed from the workflow with PyYAML from `requirements-ci.txt`) with `--no-fail-fast`, and removes the checkout. A red run refuses the push and names the failing test ids; a green one stores `windows ok head=... host=... commands=N seconds=S`, which `go-req` prints (nothing is added when none ran for that head). When `PG_LAND_DEPLOY_HOSTS` names the host registry, `go-req` also runs `plangraph land-train deploy-plan --probe hosts`, prints its `deploy: family@host, ...` field and names each refused target; with `PG_LAND_KEEPER_L1` set the refused targets are filed as blocker items through the keeper `define` command.

`merge_batch build` requires a successful full Tests run on the exact head of each part that changes shared test
execution, setup, fixtures, or workflows, including the Rust toolchain pin and shared deadline and process-group code.
The part table shows the run ID. This requirement also applies with `--force-set`. The documented `tools/merge_batch.py build`
path in the [batch runbook](docs/batch-merge-check.md) checks changed-test replay with exact pytest node outcomes and saves both output streams. Train 68 used manual readiness. Active adoption is pending.

Outside lane preflight, with sccache on PATH and the effective `RUSTC_WRAPPER` being sccache, the Rust step builds in a private per-run `CARGO_TARGET_DIR` that is deleted at the end (also on failure) when free disk is at least `PLANGRAPH_PREFLIGHT_MIN_FREE_GB` (default 20); without sccache, or with less disk, it prints one line and uses the shared target. Orphaned `preflight-cargo-*` dirs older than 12 hours are pruned before a private target is created. `RUSTC_WRAPPER=sccache` is set only when unset; `SCCACHE_CACHE_SIZE` comes from `PLANGRAPH_SCCACHE_CACHE_SIZE` (default 20G). Before any build preflight trims the shared target (over `PLANGRAPH_CARGO_TARGET_CAP_GB` it is removed; `cli-tests/<hash>` builds are kept to the newest `PLANGRAPH_CLI_TESTS_KEEP`, default 3, and 24 h), then builds pg-policy once into `policy-bin/<source hash>` of that target (equal sources share a warm build, different sources never share an artifact; the newest 3 are kept) and hands a private copy to the policy step as `PG_POLICY_BIN`, outside the 60-second check bound. See docs/TESTING.md.
`tools/merge_batch.py land` merges the batch PR with one `Plan-Item` trailer per item of every included part and for the batch `--plan` key, plus one `Review-Run: KEY RUN_ID PART_HEAD` line per recorded part review, in the merge commit body, and runs `plangraph merge-close` once after the batch landed, so the keeper closes the items its merge names; the job's report goes to stderr and a failure or a missing binary never fails the land. Merge candidates require full coverage under [CI selection and full-run reuse](#ci-selection-and-full-run-reuse). When the batch head has no green full run, `land` labels the batch PR `ci-full` and refuses until that run is green. An approval file with an `APPROVED-BY: <name>` line (the operator or his attended session) covers every part, so no per-part seat run is needed; `land` refuses a one-part batch while another pull request is ready (`train_required`). `merge_batch.py fold --name N --prs P,...` merges more pull requests into a built batch and records them as parts.
`tools/merge_batch.py land` lands in the mode of the `landing.mode` setting of the batch's repository (`tested-ff`, `train-pr-merge`, `single-pr`; D-6540, details in `docs/operations/spawner-land-go.md`). `tested-ff` pushes the batch head with `--force-with-lease` on the tested base after the same gates and reads the outcome from main (no merge commit); `train-pr-merge` merges the batch pull request as above; `single-pr` lands one part only. An unknown mode refuses the land before any GitHub call. Every landing writes a receipt and a telemetry row naming the mode (`landing-report`, `landing-settle`, `landing-backfill`); a landing without its row fails. `tools/ci_select.py select --event push --statuses FILE --tree T --land-creator-id ID` runs only the fast jobs for a commit with the land App's `land-auth` and a matching `ci-full` status, and the full suite otherwise.
With Keeper configured, `push` journals the open train manifest and `review` refreshes it for a pushed train. `land` checks keeper dependencies before merging. Each dependency must be done, present in the same train, or recorded as included in an earlier landed train. `abort` marks an unmerged train abandoned. Run `tools/merge_batch.py settle` from a checkout of the same repository to reconcile trains. The lander freezes the mode and receipt inputs before attempting to land. The journal can supply those inputs if local state is lost. Tested fast-forward settlement requires an explicit seat-policy acknowledgement at item closure. Settlement leaves open PRs pending, marks closed unmerged PRs abandoned, and verifies merged commits on main before saving the checked part outcomes and advancing the cursor. A documentation fold failure is reported while settlement continues. The [keeper deployment notes](docs/keeper-postgres.md#schema-and-migrations) cover host verification, guarded writer stops, and the landing timeline.
On repositories with a deployment manifest, `land` refreshes the fleet deployment guard before moving main. See the [landing fleet check](docs/landing-train.md#check-the-fleet-before-landing).
Batch GO requests use Keeper's train trailer reader. A legacy bare item ID is
ignored when the active train also carries its qualified key. The request
refuses a bare ID with no twin and names the commit.

For keeper-backed landing, give `merge_batch.py build --review-runs FILE` the item-to-run mapping
for each PR. Build and push both check review bindings, keeper dependencies, the base, and the
schema change before publishing a train. See [landing trains](docs/landing-train.md).

`tools/merge_batch.py push` also waits without an overall deadline and forwards
git and hook output to stderr while the hook enforces its per-step bounds.
Preflight, the affected-test runner and `plangraph fast-checks` put rustup's bin directory (`$CARGO_HOME/bin`, else `~/.cargo/bin`) first on their children's `PATH` when it is missing, so they find cargo from a non-login shell. An owned receipt run waits for a cargo pool check slot (`<target>-pool/slot-N`, with slot zero reserved for writers) for `PG_FAST_CHECK_SLOT_WAIT_S` seconds, default 900. A timeout or a one-slot pool exits 75 busy before any check runs. Affected mode lints the crates whose sources changed and tests those crates and their dependents. The Rust step resolves `protoc` (`PROTOC`, then `~/.local/bin/protoc`, then `PATH`) before cargo when a target pulls a protobuf build script, and refuses within a second with a named message when it is missing. The shared subprocess runner kills the process group on a caller-supplied
timeout or interruption, including nested worker sessions on Linux, then reaps
git before reporting the failure.
When a Rust compile check fails in the shared target, preflight logs the clean target
and reruns the check there once. It uses that result and keeps the clean target for
the remaining Rust checks in the run.

The commit policy reads its exemptions from the base commit and checks the entire
stack against `origin/main`.
Within the policy family every check runs and all failures are printed, followed by a `policy: N check(s) failed:` block with each failed check's first error line. Use `--keep-going` to collect all failures or `--fast`
to skip affected tests in a direct run. The pre-push hook runs preflight with
file-only affected tests for the pushed revision, using the pushing checkout's
virtual environment when present.
On landing train refs (`train/*` and `land/train-*`), `PREFLIGHT_FAST=1` forwards `--fast`.
On `land/*`, `PREFLIGHT_SKIP=1` reports that the local test stage is skipped and
still runs the fast push gates. Phase pushes ignore that legacy flag and run
affected preflight. Other refs refuse the flag. On a train push, a missing
`plangraph` binary is reported by name. An attribution failure identifies the
resolver commit and the invalid trailer.
Private scrub words come from `PLANGRAPH_SCRUB_WORDS` or `~/.config/plangraph/scrub-words.txt`;
when neither is present, public rules still run but scrub reports SKIP with a reason.
`PREFLIGHT_TOOLS_DIR` overrides tool paths in direct preflight runs.
The revision controls `FILESIZE_REQUIRE_BASE`, `NEWCODE_BASE` and `CHANGELOG_BASE`
are scoped to policy checks. Other families receive none of these controls,
including inherited values, so nested Git test fixtures own their revision bases.
Preflight clears every name reported by
`git rev-parse --local-env-vars`, all `GIT_CONFIG*` variables, `GIT_PREFIX`, `GIT_NAMESPACE`,
`GIT_CEILING_DIRECTORIES` and `GIT_DISCOVERY_ACROSS_FILESYSTEM`
before starting the selector. The selector repeats this before pytest, and the
pytest conftest clears inherited bindings and disables global/system Git config
before initial nested conftests load, then repeats the guard at session start and
before test fixtures.
Discovery failures refuse to launch tests. The hook's own Git and policy calls
retain the caller's context; temporary test repositories keep their own hooks.
Changes to Rust sources or Python tests select `tests/test_spawner_import_guard.py`
in affected CI runs. The guard identifies bare Python subprocess launches and keeps
pytest modules and test helpers out of Rust-launched Python snippets. Use
`test_python::command()` in Rust tests and `python_test_env()` in Python tests
to select the checkout's interpreter and `src/` path.

`tools/merge_batch.py plan` and `build` fetch origin and measure each PR against
`origin/<base>...<head sha>` with Git, so refresh merges and GitHub's truncated
file lists do not inflate sizes or hide HIGH paths. The `GENERATED` column
reports Cargo.lock, `generated/` trees and minified-file lines separately; these
lines are also included in `LINES` and the batch cap. Both rename paths count
for HIGH checks. For stacks, each PR still displays its diff against the batch
base; the batch cap counts each layer against its parent head once (`batch_lines`
in JSON), preserving per-PR stack contributions.

PR label writes use the REST issue-label endpoint through `gh api`, avoiding
`gh pr edit` and its deprecated Projects (classic) GraphQL fields. The merge
batch helper reports a label as added only when the returned label list contains
its name; missing labels or malformed responses leave `labeled` false and warn.
`merge_batch.py push` labels a train PR it opens into main `ci-full` this way (a label it has to
create gets its own description); an unconfirmed label is a warning, and `land` labels it again.

`tools/merge_batch.py build --name NAME --prs 1,2 --plan plangraph:KEY` records the
batch PLAN key. `--deviations TEXT` records nonconformance, including forced
build exceptions. Record a keeper-bound spawner review for each included
Plan-Item with `review --name NAME --pr N --run-id RUN_ID`. Both `go-req` and
`land` recheck the recorded item key, head, and verdict. Use `--file PATH` to
record a supplementary review with a full `HEAD` and final `VERDICT`.
`push --name NAME --ci-run ID` records the full batch CI run's
head, status and conclusion; repeat push after CI completes. A push without an ID
refreshes an existing run only on the same head; a new head clears it.
`go-req --name NAME` prints one batch GO-REQ with PR, full head, diff stat, part
reviews, CI and the final PLAN block. It refuses absent/stale ACCEPT evidence,
non-green or missing CI, and workflow edits whose touching commits lack a
`Gate-Edit: D-<id>` trailer, including edits introduced by merge resolution (a main-into-lane merge that resolves a workflow conflict carries the trailer in its own message: the commit gate refuses it at push and in CI, and `build` refuses a PR head with such a merge before it builds). The batch key appears in both GO-KEYS and the landing merge trailers; part Plan-Items do not
stand in for the batch's PLAN key. The PR body, GO request, Keeper preparation, and single-PR part count use the parts still active at the pinned train head. `tools/merge_batch.py land` always passes a merge commit `--subject` ending with `(#N)` for the batch PR and refuses a custom `--subject` without `(#N)`. When the keeper schema advances (computed from `schema_pg.registry_version` without executing branch code), `merge_batch push` writes `MIGRATION <version>` and the `plangraph keeper-restart` deploy rule into the PR body, `go-req` prints both alongside `PLAN`, `ci-gate` enforces the line with `land-train require-migration`, and `land --go-row PATH` requires the standalone `MIGRATION <version>` field on the exact PR head GO row. See [keeper migrations](docs/keeper-postgres.md#schema-and-migrations).


After land reports included parts as merged, cleanup
invokes `pg-worktree-sweep --apply --delete-remote --include-merged` with exact
saved SHAs, worktree paths and branches for landed parts. The same pass checks
other idle worktrees under the scanned roots for local removal. Configure
`PG_PINS` and `PG_SWEEP_CLAIMS_READER="PYTHONPATH=/path/to/plangraph/src /path/to/plangraph/.venv/bin/python3 -m plangraph.keeper.cli sweep-claims"`; authority failures
protect host state and cleanup errors never fail land. See [pg-reap](docs/pg-reap.md)
and [lane lifetime](docs/lane-lifetime.md) (`plangraph lane-cleanup`, restore, retry).

## CI selection and full-run reuse

Hosted CI and the Dell driver install Python wheels from the same hashed
dependency lock. Use the [local setup command](docs/setup.md) to reproduce it
in a virtual environment. Grouped weekly updates run their own
[CI checks](docs/ci-gate.md#python-dependencies).

The general Python shards exclude the keeper suite from both affected and full
runs. The PostgreSQL keeper job and the Dell replay select keeper and contract
tests without filtering on SQLite source text. Local affected checks route
selected keeper and contract files directly to the disposable PostgreSQL fixture. Temporary PostgreSQL exceptions
are recorded by exact pytest node ID and reason in
`tests/keeper-postgres-skips.json`.

Use `apply_batch --dry-run` with a Keeper connection to validate edits that
submit `done_criteria`. The [atomic preview](docs/KEEPER.md) reports the op
indexes and missing amendment fields without applying the batch.

When the `select` job runs for a same-repository pull request targeting the default
branch, it can reuse full coverage from the latest `workflow_dispatch` run of the
Tests workflow on the exact PR head SHA (D-7162). The selector runs from the PR
base and uses authenticated GitHub requests. It verifies the run and attempt,
requires the configured `CI_FULL_DISPATCH_ACTOR_ID` as both actor and triggering
actor, and checks that every required job in the full matrix completed successfully
in that attempt. It rechecks the latest run after reading the jobs.

The dispatch must use the same `.github/workflows/tests.yml` blob as the base and
the PR workflow. The PR merge tree must equal the dispatched head tree, the base
must be an ancestor of that head, and the local actions, selector and job matrix
must match the base. Missing, stale, partial, failed or mismatched proof selects
the full suite for that PR.

On reuse, the PR still runs public scrub, file size, new-code language and
changelog/docs checks. The base-pinned replay archive policy runs in `select`
before reuse is accepted. `ci-gate` still checks PR commit trailers and verifies
computed GO when its evidence file is present. `select` records the verified
dispatch run, attempt and workflow blob for `ci-gate`. Fresh `ci-full` status
evidence requires the run to execute the full suite itself.

Outside this reuse scope, `tools/ci_select.py` requires full CI for manual
dispatches and merge candidates targeting `main`, including `land/train-*` heads
and PRs labelled `ci-full` without `land-part`. Other runs use the affected
selection, which can still select the full suite for some inputs. Pushes of
merges whose first-parent diff is only eligible skill text and docs run the fast
jobs (D-7122).

Title and description corrections use the isolated `ci-pr-description` policy check. The legacy landing reader looks up attempt 1 when metadata evidence omits the attempt or reports null. Base edits still run normal CI (see [CI gate](docs/ci-gate.md)). Ordinary draft lane checks report a literal `ci-gate` without test proof. The legacy landing readers exclude this check from CI admission.
Marking a draft ready starts no run; `merge_batch land` names a pending required check and exits. `land` also asks `plangraph main-state --admit` and refuses with `main_red`, `main_pending`, `state_unknown` or `ref_not_forward_only` while main is not green (`EXCEPTION:main-red-fix` passes only while red; see docs/ci-parallel.md).

Every writer commit fixing keeper items needs one `Plan-Item` trailer per fixed
key, including subitems of a larger item. `ci_commit_gate.py check --base BASE
--head HEAD --item-text PART.txt` warns for uncovered keys; GitHub CI reads the
matching PR event automatically. See [the commit gate](docs/ci-gate.md).
A merge resolution that removes a test needs its own `Test-Removal: D-<id>`
trailer, including when a later commit restores the test.

CI job ids stay fixed; each job's display name and the per-job audit are in [the CI gate page](docs/ci-gate.md).

plangraph is public; the plans it tracks usually are not. Keep that difference clean.

The feeder's `deploy/feeder/house-rules.md`, policy, and service are Rust test inputs.
`tools/ci_select.py` selects Rust CI for changes to these inputs and to
`src/plangraph/review/prompt.py`. Rust tests check the feeder templates and default
policy, exercise the Python review brief, and compare the Rust and Python output delimiters.

## Setup and tests

New devstack keeper configs require `PLANGRAPH_DECISIONS_REPO` naming a decisions
checkout; existing valid configs are reused when it is unset. Process waits in
devstack and orchestrator scripts use `plangraph wait-pid` (exact PID or PID file,
never `pgrep -f` pattern scans). Explicit setup
adds missing `repos.decisions` at `origin/main` privately and preserves all existing values.
See the [keeper install config](docs/RUNBOOK.md#1-init-and-config).

Python 3.11+ (CI runs 3.12). `tests/conftest.py` puts `src/` on `sys.path`, so there is no
install step; the keeper tests need Linux, macOS or WSL, the rest run anywhere.
The MCP snapshot guard has a path-specific `tools/new_code_allowlist.txt` entry
<!-- D-7209 (2026-12-11) grants the Python edits of the keeper's SQLite removal. -->
<!-- D-7215 (2026-12-14) grants the Python edits of the keeper GO caller switches and the review order until their Rust ports land. -->
<!-- D-7216 (2026-12-15) owner: the one Python line of a Rust port may pass runtime variables to the declared Rust subcommand; Codex 0.177.4 on dell and the workstation; Kimi K3.1 Pro and Gemini may seat reviews; gpt-6.2-sol research runs at high effort. -->
<!-- D-7220 (2026-12-15) owner: the feeder runs only in dry mode until it and the pipeline are proven; the attended oversight compares its shadow decisions with the real placements every pass; tools/ci_select.py is ported to Rust in full. -->
<!-- D-7221 (2026-12-15) owner: nothing enters beta without a passing review of the whole alpha range by two reviewer families outside the writer families (plangraph review --gate, beta ruleset status review-gate); whole-range alpha review is the default; beta takes only CI and small fixes, no second review; the attended session implements this gate itself. -->
<!-- D-7222 (2026-12-16) owner: finish until the main, beta and alpha reviews are done and every HIGH and MED finding is fixed; a Python finding is fixed by moving that behaviour to Rust in the same batch, never BLOCKED (grant for Python-Edit on the caller cutover and deletions of such ports); review gates change only as one reviewed green unit once the repository is stable. -->
with `(D-5062), retired by MCP-RUST`; keep lane exceptions scoped to that lane's files.
The D-5504/D-5506 `mcp_tools.py` exception only splits schema data out of the full Python MCP transport; it also retires with MCP-RUST.
Keep both OOM diagnostic regression and quota snapshot module/test entries in `tools/new_code_allowlist.txt` when merging these concurrent in-flight changes.

```bash
python -m pip install -r requirements-ci.txt  # dev deps, including pytest-xdist and jsonschema>=4
python tools/affected_tests.py --base origin/main --run -n auto  # writers / PR / L2
python tools/affected_tests.py --full --run -n auto              # full suite with the CI timeout harness
```


`cargo test --manifest-path rust/Cargo.toml -p pg-spawnd --test benchmark_rows`
checks the catalog schema and strict route admission. Both the schema and the
legacy provenance fixture select Rust CI checks.

The selector follows static Python module launches (`-m`) and calls through
`tools/*.sh`, including imports in shell Python heredocs. Deleted Python modules
use the base revision’s importer graph. Local file-only checks skip deleted leaf tests and
name surviving importers with no reachable test. A deletion with no remaining importer adds no tests.
Outside local file-only checks, unresolved deletions select the full suite.
Deleted `conftest.py` files select the full suite for
implicit fixture consumers. Local preflight refuses these full-suite selections.
The affected selector falls back to the full suite for shared fixtures and suite
configuration; unmapped code selects a bounded smoke set (tests naming its directory,
at most 12, plus `tests/test_affected_tests.py`), and CI/main keep the full suite; documentation, `changelog.d/` fragments,
build artifacts, and `.md`/`.rst`/`.txt` files no test names, select no tests. Under `docs/` and `status/` only documentation files (`.md`, `.rst`, images) select no tests; any other file there (`docs/conf.py`, `status/x.toml`) goes through the normal mapping. Do not bypass a conservative fallback on PRs.
Pass `--head <revision>` for a committed-only comparison, excluding staged,
worktree and untracked changes; omit it to include checkout changes. The selector puts the tested checkout's `src/` before inherited `PYTHONPATH` entries for pytest. A changed Rust or Python test file always keeps `tests/test_spawner_import_guard.py` in the selection, also when the local cap of 39 files defers other tests to CI. When fast checks select Python work, `--require-tests` requires at least one test to execute before reporting success.
Each affected pytest invocation gets a separate basetemp under the selector's
private run directory. The selector removes that directory on exit. On Linux,
disk hygiene can reclaim an abandoned run directory after its lease is idle.
Reproduce speed measurements with `bash tools/measure-test-speed.sh both HEAD`;
the fixed runner.py sample does not modify files, and the full run uses a 6 GiB
systemd user scope. Use `affected` or `full` to measure each separately.

Rust review record assertions run on every platform; keeper-backed assertions run only on Unix because the keeper imports POSIX `fcntl`.
Rust review tests also execute keeper evidence and planner routing code; changes to `src/plangraph/keeper/errors.py`, `src/plangraph/planner/routing.py`, `src/plangraph/planner/measured_down.py`, `src/plangraph/planner/provider_stop.py` and `src/plangraph/routing_support/liveness.py` select Rust CI through `RUST_INPUTS`. `rust/pg-spawnd/tests/witness_job_identity.rs` reads `src/plangraph/config/prompt_transport_v1.json`, so that contract file is a `RUST_INPUTS` entry as well. `rust/plangraph-cli/src/runner/config.rs` tests parse `docs/operations/ci-runners.example.toml`, which is a `RUST_INPUTS` entry too. `rust/plangraph-cli/tests/site_config.rs` parses the example in `docs/site-config.md`, so that page is a `RUST_INPUTS` entry as well. `rust/pg-spawnd/tests/ci_step_timeout.rs` reads `.github/actions/bounded-step/action.yml`, so that action file is a `RUST_INPUTS` entry as well. `rust/pg-spawnd/src/role_header.rs` embeds `src/plangraph/config/role_headers.json`, so that header table is a `RUST_INPUTS` entry too. `rust/pg-spawnd/src/round_progress_tests.rs` reads the round setting in `src/plangraph/settings.py`, so that file is a `RUST_INPUTS` entry as well.

`plangraph ci select` selects `rust` and `rust-windows` through the shared `rust`
output for paths in `RUST_INPUTS`, including documentation under `docs/schemas/`.
The Claude writer launcher embeds `skills/batch-writer/SKILL.md`, so edits to that
skill also select Rust CI. og-memory pins `skills/structured-memory/SKILL.md` the same way. `src/plangraph/config/secret_paths.json` is a `WORKER_INPUTS` entry, so a change to it alone selects `rust` and `rust-worker`. `rust/plangraph-cli/src/ci_select/input_tests.rs` scans `rust/` for include
literals, manifest-relative reads and checkout-relative inputs. Register new inputs in `rust/plangraph-cli/src/ci_select/inputs.rs`. For deployment tests, register each systemd unit
and environment template they read. The merge-close tests read the
`pg-reconcile-merged` and `pg-merge-close` (with `-continue`) service and timer units.
`deploy/manifest.toml` and every unit suffix of `DEPLOY_UNIT_SUFFIXES` (also as `.in` templates) are `RUST_INPUTS` entries: the `deploy_manifest` tests read them.
Add an explicit selection case in `rust/plangraph-cli/src/ci_select/input_tests.rs` for inputs the scan misses, such as unit
filenames joined to a deployment directory by a helper. `rust/pg-spawnd/` and
`rust/Cargo.*` also select `rust-worker`; its helper and tests share the cached target.
Files read or executed by Rust tests (for example `src/plangraph/catalog_data.py` and `src/plangraph/routing_errors.py` run by `rust/pg-spawnd/tests/mimo_output_cap.rs`, and `.claude/settings.json`, whose SendMessage hook entry `rust/pg-hook/tests/settings_registration.rs` runs) are listed in `ci_select.RUST_INPUTS` so changes to them select the Rust suite.
The scheduled review probe test imports `src/plangraph/planner/__init__.py` and embeds
`deploy/systemd/plangraph-review-probe.service` to exercise its `ExecStart` command.
Both paths select Rust CI through `RUST_INPUTS`.
The router liveness installation test selects Rust CI when its deployed config or watchdog changes.
`skills/router-core/SKILL.md` selects Rust CI because the batch CLI tests check its command examples; `tests/fixtures/replan_slice_definition.json` does because the spawner's replan test asserts it.
`ci_select.RUST_WORKER_INPUTS` lists inputs that also select the standalone
Temporal worker job, including `tools/probe_admission_policy_guard.py`.
Include paths passed through read helpers too: `pg-hook` reads `docs-map.d/`,
`docs/rust-hooks.md`, `tools/new_code_allowlist.txt` and its parity corpus at
`tests/hooks/parity_payloads.json`; all four are explicit selector inputs.
`setup/manifest.toml` and `docs/setup.md` select the Rust job because the CLI setup contract test (`rust/plangraph-cli/tests/setup_contract.rs`) reads them.

Run `cargo test -p <crate>` from `rust/` for each affected crate. Documentation
mapping for a crate covers its own paths, not shared workspace manifests or locks.

Run `plangraph brief-tests --repo CHECKOUT -- FILE ...` to find Python and
Rust test files naming any path in a writer or review brief. Pass
`--check LIST` before `--` to validate the brief's existing JSON array of test
paths. A refusal lists every missing path. Rust preflight uses the same lookup
to select integration tests for a Python-only tool change. Native writer briefs
render the required paths from the card's write set, and review briefs read
them from the committed diff. The native check gate verifies the writer's
test inventory against the actual diff.

### Rust builds and toolchain bumps

The repository-root `rust-toolchain.toml` is the single Rust release pin shared
with all CI jobs through `.github/actions/setup-rust`, including Windows.
Rustup selects it from both the repository root and `rust/`, so root-level
`cargo build --manifest-path rust/Cargo.toml` uses the same compiler as:

```bash
cd rust
cargo build -p pg-spawnd --release
cargo fmt --check
cargo clippy --all-targets -- -D warnings
```

Toolchain-only changes select all CI suites, the Python pin guards, and local Rust
preflight checks. Dell installs this pin before mounting its direct sysroot.

**Bump step:** open one PR that changes the channel in `rust-toolchain.toml`
and fixes the new lints, without weakening `-D warnings`. Run every Rust CI job
(`rust`, `rust-windows`, `rust-worker`, `rust-spike`) and require green before
merging. Do not duplicate the version in workflows. The regression check is
`python3 -m pytest -q -n 2 tests/test_ci_rust_toolchain.py`.
The Rust integration test `toolchain_pin` checks `rustc --version` from the root
and `rust/` against that channel, without inherited `RUSTUP_TOOLCHAIN` overrides.
The Python guard scans every workflow and local composite action, rejecting case-insensitive
`RUSTUP_TOOLCHAIN` overrides (including container/service environments),
`cargo +<toolchain>`, `rustup run <toolchain>` and direct rustup installation/selection.
Only the shared setup may use actions whose names contain `rust` or `toolchain`.
Its upstream action is commit-pinned with an action-version comment; update that
SHA explicitly in a reviewed PR when needed, not the shared Rust release pin.

The UI job (`UI tests in headless Chromium`) installs the Chromium system packages before the timed
tests: the list comes from `playwright install-deps --dry-run`, the .deb files are cached by that list,
and apt runs as root in at most 3 tries (process group killed on timeout, `dpkg --configure -a` before
each; the third failure fails the job). `tests/test_ci_ui_browser_deps.py` checks the order, cache key,
retry bound and job timeout; a workflow-only change selects it.

## Lanes

Completed Rust ports remove only their own Python waiver from
`tools/new_code_allowlist.txt`; preserve unrelated exceptions when merging main.
`tools/new_code_decisions_index.txt` lists the OPERATOR decision ids a `Python-Edit` or allowlist
line may cite; a new id takes effect only after its own index change has merged.
Merge in-flight test entries additively so each active lane retains its own coverage.
SPAWNER-RUST-PORT slice 2 also removes the stale doctor-source waiver retired by
slice 1; its changelog fragment accounts for all four named Python waivers.
Doctor source-filter goldens live in `tests/fixtures/doctor_sources.json` and run
through both Rust unit tests and `tests/test_ps_host_sources.py`; update both
consumers rather than matching Python source text or spawning Python from Rust.

One branch per lane (`lane/<short-name>`, cut from `main`), one small PR into `main`.
The RUN-WORKTREE Python regression exception (D-5062) retires with SPAWNER-RUST-PORT.
Work that covers two plan items is two lanes.
The spawner pins the item, epoch, review round, head, and run at seat admission. `tools/seat_verdict.py` requires a standalone `TESTS:` report for a Sonnet 5.5 pass and refuses reports of denied or unrun tests. It persists the decision before delivery. Repost and backfill reuse that decision and recover its keeper receipt if the first reply was lost.
Record-derived verdicts and backfill allow an operator-ordered override only when
`override_reason` starts with `D-<n> operator` and that exact id appears once in
`router/decisions-index.tsv` in the data repository named by `PG_DATA_DIR`.
Unset or empty `PG_DATA_DIR` refuses with `PG_DATA_DIR_UNSET`; no path is guessed.
The TSV's first two columns are decision id and source (`OPERATOR`, case insensitive);
headers and extra columns are allowed. Missing or unreadable authority refuses the
exception. Explicit pin flags still refuse, and the served model must be witnessed
and the completion HEAD bound (D-5874). Rust regressions:
`cargo test --manifest-path rust/Cargo.toml -p pg-policy --test seat_operator_order`.
Seat records bind manual `tools/seat_verdict.py --key` posting to their recorded `item_key`; a different key or an explicit null is refused before token reads or network I/O. Historical records without a proven admission binding can be inspected and are surfaced for routing recovery before delivery. A review record with a checkout `head_sha` can use the head-bound record path even when response artifacts are present. Card/environment identity validation never infers a target from prompt text. Record-derived review text uses a completed OpenCode step or Claude result from `live.log` and also accepts plain-text logs. The verifier refuses fabricated tool-call markup in replies from tool-less seats with `toolless_tool_markup`. The final `VERDICT` line follows the ending rules in F8 (D-3420). Lifecycle events decide event mode: at least one JSON object with `type` equal to `step_start` or `step_finish` and an object-valued `part` is required; `text`/`tool_use` lines, quoted JSON and other typed objects alone leave a plain-text log unchanged. `codex` names the openai family in both family tables (`tools/seat_verdict.py` and `src/plangraph/review/family.py`, kept equal by a test).
The `evidence.json` path applies the same refusal to every supplied `item_key` or `key`, including explicit nulls and conflicting aliases; evidence without either identity field retains the legacy manual path. Reviewer tokens belong to the seat's model family, not the `--writer-family` being reviewed.
When evidence and a record coexist, the record's `item_key` remains binding even if evidence omits or replaces it; an unreadable or malformed companion record is refused. The record identity check also runs independently of evidence derivation on the record-only path. `--key` is required for all manual invocations, including legacy records; omitting it exits 2 before seat/token reads or network I/O.

Record-derived finish evidence uses a nonempty string from `record.finish_reason`
first, then `completion.finish_reason`, then the last `opencode_step_finish` in
`events[]`. Only recorded values count: an absent or unusable reason on that last
finish event stays unset, never falling back to an earlier event. Malformed event
entries and non-list event collections do not raise. PASS still requires `stop`
or `end_turn` and `TEST_GAMING: no`; the hermetic posting regressions use admitted seat records in
`tests/test_seat_record_finish.py` (D-5624).

For full-diff CLI seats, dispatch records `review_binding` with `base_sha`,
`head_sha`, and `diff_sha256`. The digest hashes the sorted raw Git diff
records, including paths, file modes, and object IDs. `seat_record.py` checks
that the completion repeats the dispatch binding and names the same head.
Discovery callers can supply an expected `review_binding` to require an exact
match. Records created before this field was added still support head-based
lookups.

Historical seat discovery uses `python3 tools/seat_verdict.py --snapshot plan.snapshot.json --records-dir RECORDS` (equivalently, `--backfill-dry-run`). It is local and read-only by default; `--format json` emits structured outcomes, and `--pr-cache CACHE` supplies evidenced-commit-to-PR mappings without network access. Keeper writes require `--backfill-apply --url URL --token-dir TOKENS`; only apply may enable network PR lookup with `--pr-lookup-gh`. Backfill retains the existing verdict parser, exact-head binding, independent reviewer family and PASS safety gates. It shares the spawner's locked `verdict.json` / `verdict.delivered` outbox, so completed or ambiguous sends are never blindly replayed, including when the forward path already handled the record. A nonzero verifier result is terminal for automatic backfill replay; reconcile an ambiguous delivery before any operator-authorized retry. See [the historical backfill diagnosis](docs/seat-verdict-backfill-diagnosis.md) for the original observations; Slice A has since supplied the forward completion bridge.

Run the documented `tools/seat_verdict.py --repost-transport` workflow directly
from a checkout. The tool loads its imports from `src/` when needed.

Batch orchestration and guarded outbox delivery live in `tools/seat_backfill.py`,
with compatibility re-exports at `seat_record.backfill` and
`seat_verdict.apply_backfill`. Record parsing/discovery remain in `seat_record`;
`seat_verdict.main()` remains the only keeper poster. The helper's path-specific
Python exception covers this responsibility-only split of existing code.
Explicit transport-only retries require `--repost-transport --url URL` without `--dry-run`; see the [backfill diagnosis](docs/seat-verdict-backfill-diagnosis.md).

Backfill rejects pinned or explicitly overridden seats, incomplete/nonzero-exit records, writer-family seats, and records without a strict verdict. Family independence uses the same witnessed evidence model as the poster. Any eligible CHANGES takes precedence over ACCEPT in every discovery order; replay never falls through from a terminal or ambiguous CHANGES to another accepting seat. Apply JSON separates eligibility from `delivery` (`delivered`, `failed`, or `skipped`) and includes `verifier_exit` after a send. Corrupt journals and busy shared outbox locks skip with reasons without blocking other items. PR subprocesses have a 30-second timeout; lock acquisition is nonblocking. Exact completion-head equality remains required; backfill does not permit a different head via card ancestry.

Discovery and apply JSON always include `delivery` and `verifier_exit`, initially `null`; item reasons are collected only after a record binds by item key, named prompt item, or matching evidenced PR. An item with no bound review reports `no record`, including its missing-seat requirements. Writer attribution unions Git trailers and matching implementation records; an unknown writer witness refuses independence. Record traversal uses `os.walk(followlinks=False)`: symlinked directories are pruned and reported separately on stderr, never attributed as another item's rejection reason. Presence of `pin`, `pinned`, or `spawn_pin` refuses a seat unless the value is explicitly boolean `false`. The library entry points enforce explicit apply and reject contradictory dry-run flags too. Per-seat lock-open, lock, journal-read/write, and unexpected poster errors report `delivery=failed` with a phase and exception type while allowing other items to finish; once written, a `sending` journal remains ambiguous after a crash or invalid verifier result and is never blindly replayed.

Missing configured repository paths and failed or empty Git trailer lookups refuse as `unknown writer`, never partial implementation-record coverage. PR/writer resolution errors remain reasoned per-item outcomes. Missing apply URL or token directory reports `delivery=failed` before touching the shared forward journal or lock. Library callers default absent/null `records_dir` to `~/.local/share/plangraph/spawner-records` and absent `url` to `PG_URL`, matching the CLI. Explicit backfill modes reject `--key`, `--seat-dir`, `--head`, and `--writer-family`; prompt contradiction checks recognize only known snapshot item keys rather than metadata such as `demo:GPT-4` or `demo:PASS`, while exact named-item prompt binding is preserved.

New production code must be Rust unless explicitly listed in `tools/new_code_allowlist.txt`; the host-readiness source-probe helper is a single-file exception for the pre-gate lane, retired by `SPAWNER-RUST-PORT`. `src/plangraph/spawner/redact_tokens.py` is a second one: the Python scrubber must mirror the Rust token catalog until that port retires it (D-5279).

For an offline judge brief, run `python3 tools/judge_prompt.py --findings findings.txt
--base origin/main --head HEAD --ci-summary ci.json --output judge.md`, with
`ci.json` mapping job names to conclusion strings. The prompt includes complete
findings and diff; `--byte-budget` limits whole file bodies and lists explicit cuts.
See [Lean review harness](docs/lean-review-harness.md) for seat tool modes.
Only `--tool-mode tools` advertises follow-up reads; `inline-only` reads the
spawner-inlined diff without tools, and `prompt-only` uses supplied evidence.
Gateway prompt-only config is file-backed via a portable launcher, never argv.
New Python files require a reasoned rule 9.14 entry in `tools/new_code_allowlist.txt`.
Remove a script's entry when a Rust port deletes the script. The OmniRoute GO
verification exception retired with `plangraph omniroute-go verify-ref`.

## File size

Tracked source, tests, scripts, playbooks and documentation default to 1,000 lines.
`DOC_CAPS` sets a tighter 728-line cap for `docs/SPAWNER.md`, with `DOC_HEADROOM`
reserving 60 of those lines when preflight uses `--doc-headroom`. Split oversize
files by responsibility.
The checker skips excluded data, vendored and binary files, plus paths with reasoned
`.filesize-allow` entries. `.filesize-baseline` grandfathers checked counts. After its first
write, `--update-baseline` only lowers counts or prunes entries within their caps. CI refuses
added or raised entries against the change base (`origin/main` on a PR, the pushed-over
commit on a push to main).

Pre-push and its file-size preflight invoke the installed checker with `--head`. For each
pushed tree, the checker resolves one immutable Git tree and reads its file contents,
allow-list, baseline and source cap from it, ignoring Git replacement objects. It parses
one top-level literal integer `LIMIT` from that tree's `tools/check_file_size.py` as data.
The installed checker refuses declarations outside 1–1,000 and invalid or non-regular
policy files. A tree without the policy file uses the historical 800-line source cap.
Public scrub rules also come from the pushed head. Preflight removes its temporary detached
worktree after success or failure. The file-size gate refuses malformed Git batch headers
with a single reason line. `--head` is read-only and incompatible with `--update-baseline`.

New Python source outside tests needs a `path | reason (D-id)` line in
`tools/new_code_allowlist.txt`, which `python3 tools/check_new_code_lang.py` reads; for
example the keeper's host-sample store stays Python because the keeper is Python (D-5038).
The `spawner/gateway_models.py` entry covers a responsibility-only extraction of existing Python model admission and row parsing; `gateway_witness.py` keeps compatible re-exports.

## Lesson catalogue

`lessons/catalogue.jsonl` keeps every lesson, incident and follow-up item the keeper cancelled
or merged, one JSON object per line: `key`, `title`, `symptom`, `cause`, `fix`, `enforced_by`
(a `path::test` on main or `null`), `keeper_state`, `class`, `merged_into`, `first_seen` and
`recurrences`, plus dated `notes` for archived recurrences. The text is scrubbed like any
public file (`<host>`, `<user-path>`, `<private>` placeholders); the keeper item holds the full text.

- `plangraph lessons search <terms...> [--limit N]` ranks entries by how many terms match and
  where (title and key first, then symptom and cause, then fix) and prints key, title, cause,
  fix and `enforced_by`. It exits 1 when nothing matches.
- `plangraph lessons seen <key> --note <text>` sends one incident to Keeper for an active
  item. Use the full key for an item that exists only in Keeper. For a cancelled or done
  item it prints the `pg define` command for a `<ID>-RECUR-<n>` successor. The archive is
  read-only. Search uses Keeper incident counts where available and archived counts otherwise.

Search finds the catalogue by walking up from the working directory, or takes `--catalogue PATH`.
`rust/plangraph-cli/tests/lessons_catalogue.rs` fails CI when a line misses a required field.

## OmniRoute setup

plangraph is the only home of the OmniRoute setup (D-7201): the model registry `catalog/ai-registry.json` and its renders, the appliers and GO gate in `deploy/omniroute/`, the client surfaces in `deploy/omniroute/clients/` and the registry tools in `tools/registry.py` and its siblings. The appliers need `AUTOOS_OMNIROUTE_URL` or `OMNIROUTE_PORT` (there is no default gateway port) and read endpoints of self-hosted models only from the git-ignored keys file. Tests: `pytest tests/omniroute tests/test_omniroute_home.py tests/test_skill_routing_registry_commands.py`. The checked-in files carry no host, address, account or key: probe evidence that names a site stays out of the repository.

## AutoOS references

`python3 tools/autoos_refs_check.py --only opencode` scans the OpenCode config root alone for AutoOS paths in `instructions` entries and skill links.

## Changelog and documentation

Every PR records its changelog only in `changelog.d/<ITEM-KEY>.md` (several parts of one item: `<ITEM-KEY>-<n>.md`). Add a non-heading entry line against the merge-base; fragments must be direct children and README.md is excluded. Do not edit `CHANGELOG.md` in an ordinary PR, including doc-only edits, deletions or edits later reverted in the range. The gate checks each commit; merges may inherit parent ledger edits, but must preserve additions and cannot invent ledger lines or discard common base lines (unless a parent already deleted them) without a release trailer. A release commit is recognized only by a nonempty `Release: <version or release description>` trailer in its trailing trailer block (case-insensitive); body prose and empty trailers do not qualify. Release maintainers run `python3 tools/changelog_fold.py`, then commit the folded changelog and fragment deletions with that trailer. `--check` writes nothing and exits 1 while fragments remain; empty and heading-only fragments remain with a warning. A release trailer permits the CHANGELOG edit but does not waive the fragment requirement for code changes. Non-doc changes may instead carry `Changelog: skip (<reason>)` on every non-doc commit, with a nonempty reason for typos or format-only edits; merge commits do not count. Neither skip trailers nor fragments excuse a non-release CHANGELOG edit. The changelog/docs checker recognizes the maximal trailing run of paragraphs made entirely of trailer-shaped lines. Attribution paragraphs such as `Co-Authored-By` and `Claude-Session` may follow policy trailers across blank lines; prose after a skip ends its eligibility.

Add one UTF-8 rule per source path or glob under `docs-map.d/`. Name the file with the lowercase SHA-256 of the trimmed source followed by `.map`. Use `<path or glob> -> <doc>[, <doc>...]`, sort the alternatives, and end the line with a newline. Every matching rule requires an update to one of its listed docs. `*` and `?` stay within a path segment, and `**` spans segments. `docs-map.d/policy` sets the inclusive enforcement date. To inspect the current rules, run `pg-policy --render-docs-map`.

Run `pg-policy --check-changelog-docs --base origin/main --head HEAD` to check the committed range. The pre-push hook runs the same checker with `--warn-only`. Source changes under `rust/`, `src/`, `tools/`, and `deploy/` need coverage. When you map or remove a previously uncovered source, update `docs-map.d/unmapped.json` to remove the entry. The inventory can only shrink. To compute it from a committed revision, use `pg-policy --render-docs-map-unmapped [REV]`.

Mapping changes use protected review. Local preflight gets its `pg-policy` cache key from the checkout's Rust CI helper, which accounts for shared checker sources and Cargo configuration.

`tests/fixtures/writer_docs_map.json` exercises the Rust parser and glob matcher. Writer finalization uses committed head rules. CI also retains merge-base rules.

Shared `rust/Cargo.toml` and `rust/Cargo.lock` stay unmapped unless an existing workspace-wide doc applies; their mappings follow the head revision so retired crate-specific rules do not block other crates. Other paths retain merge-base and head enforcement.

## Commits

Every commit message ends with one trailer paragraph — no blank lines inside it:

```
Plan-Item: plangraph:<KEY>
Co-Authored-By: <author> <noreply@example.com>
```

A merged commit whose trailers fail the CI commit gate is never rewritten. A router decision adds its full sha to
`tools/ci_commit_exempt.txt` in a commit that carries `Gate-Edit: D-<id>` in the same trailer paragraph. The gate reads
the list from the base commit, so the row has to merge to `main` before the pull request that holds the commit can pass.
A row for a test-removal failure is added only after the branch asserts the removed behaviour again; the comment line
above the row names the decision, the pull request and that test.
Each row is one comment line (`# D-<id>: #<pr> <reason>`) followed by the full 40-hex sha on its own line.

## No secrets in the history

This repo is public: never commit a password, token, hostname, IP address, e-mail address
or home path — not in a diff, not in a commit message. Keep
`python -m pytest -q tests/test_split_make_public.py` green: it is the guard that keeps the
public split public, and it fails on exactly those leaks. CI runs on GitHub-hosted runners
only.

Fast checks must run `python3 tools/preflight.py --base origin/main --head HEAD --fast`
on the exact committed head. Public rules from `manifest.toml` and `scrub_ci.toml`,
credential shapes and the configured private words run together (the ipv6 loopback address and the RFC 3849 documentation range are allowed, like the ipv4 test ranges). The legacy
`tools/preflight_private_scrub.py --base origin/main --head HEAD --words FILE`
entry point also runs all these rules. Hook, CI and fast checks share
`scrub_check.scan_content`; committed checks exclude inherited line occurrences.
The SSH tests' loopback and documentation-range IPv6 values are scoped by file,
rule, and SHA-256 in `scrub_ci.toml`.
The worker-core Cargo manifest has a value-scoped high-entropy exception for
the public Windows SDK process feature.

Install the pre-push scrub gate (scans the files changed in the pushed commits with
`tools/split/scrub_check.py`, refuses on any hit, prints only `file:line: rule`):

```bash
git config core.hooksPath tools/hooks        # per clone; undo: git config --unset core.hooksPath
```
Or set `PLANGRAPH_PUBLIC_REMOTES` to comma-separated remote substrings (empty items ignored) and run `python3 tools/check_push_gate.py --install PATH`; audit with `python3 tools/check_push_gate.py --root DIR` (unset or empty: all remotes are public; installation refuses without writing).

The private word list is never stored in the repo: point the hook at it via environment,
`PLANGRAPH_SCRUB_WORDS=<path to words.txt>` (optional extra allowances: `PLANGRAPH_SCRUB_RULES=<path to rules.toml>`).
Unset, the hook uses `~/.config/plangraph/scrub-words.txt` (requires `chmod 600`).
A missing default warns once that the private-word rule is inactive; public patterns still run.
An explicit missing or unreadable list refuses pushes to any remote. The env list wins.
Remotes are public unless `git config remote.<name>.plangraph-private true` is set:
that skips private-word matching, not public patterns. Classification uses local config only.
Diagnostics never show matched values or the words-file path.

For an existing branch refreshed by merging known `origin/main` history, the hook
selects affected tests from the merge-base with `origin/main` when that base
descends from the remote branch head. Public scrub still covers the original
pushed range, passed separately to preflight as `--scrub-base`.

For a merge batch, the hook fetches and prunes origin branch refs before selecting
tests. When the range starts in known `origin/main` history and every second
parent is reachable from `refs/remotes/origin/*`, local
affected tests cover each merge's `git show --remerge-diff` (conflict resolutions
and evil-merge edits), files changed by at least two parts, and every non-merge
commit on the batch's first-parent chain. Exact commit ancestry is required;
unpushed or locally rewritten heads, unavailable fetch/history, octopus merges,
and ranges without a first-parent base fall back to normal affected selection.
Existing feature or partially published batch tips outside main history also
retain normal selection, preserving interactions with their earlier commits.
The selection log names the mode and counts parts, delta files, and selected tests.
This changes only test selection: scrub, policy and Rust steps still run, and
batch CI runs the full suite (rule 3.42 a).

## Shadow merge decision (D-5252, slice 1)

`python3 tools/merge_gate.py facts.json` prints `GO <sha>` (exit 0) or
`REFUSE <code> <detail>` (exit 1); it only reads that file. No collection,
network, merge, GO-row write, verdict post or item closure is implemented.
`merge_gate_core.decide(facts)` is pure and returns one immutable decision.
Facts: `head_sha_at_check`, `head_sha_now` (full lowercase SHA), `required_checks`
(nonempty names), `ci_checks` (complete latest-per-name records with `name`,
`head_sha`, `status`, `conclusion`), `seats` (`family`, raw `verdict` text,
boolean `pinned`, `open_findings` severity strings), `writer_families`,
`changed_paths`, `tier`, `plan_key`, `item_key`, boolean `preflight_present`,
and `main_changed_production_paths` (complete main delta since CI base).
Path lists include deleted paths and both rename sides. Missing facts refuse;
only completed success checks pass (unrequired suites may be skipped).
The trusted future collector owns
completeness, freshness and evidence provenance; this CLI grants no authority.
First refusal wins: head, CI red/pending, seat absent/pinned/family/findings/
acceptance, gate path, tier, PLAN key, preflight, stale green (rule 3.19).
Python imports the existing strict seat parser/coverage and trailer door table. Required checks and fragment-path restrictions are collected through the Rust CLI before the shadow gate makes its decision.
Additional conservative path categories cover docs-map, deployment, allowlists,
redact/auth and gate/check/scrub tools without copying the door list.

The facts object and every CI/seat record require exactly the keys above;
missing, renamed, non-string or extra keys refuse (`ci_pending` for facts/CI,
`seat_missing` for seats). Top-level schema validation precedes the semantic
refusal order; CI/seat record schemas are validated at their respective stages.
Wrong value types, UNKNOWN values and duplicate evidence never yield GO.
Required/check names, writer/seat families, severity lists and normalized path
lists must be unique; every supplied seat must independently parse as accepting.
Malformed CI values refuse `ci_pending`; malformed writer families refuse
`seat_family_is_writer`; malformed seat pinning/findings/verdicts refuse
`seat_pinned`/`finding_open`/`seat_missing`, respectively. Duplicate seat families
refuse `seat_missing`, duplicate changed paths refuse `gate_path`, and duplicate
main-delta paths refuse `stale_green`. LOW-only findings remain nonblocking.
Item/PLAN keys must match `[A-Za-z0-9_.-]+(?::[A-Za-z0-9_.-]+)?`, with no UNKNOWN
component; invalid keys refuse `plan_key_mismatch`. String-list entries must be
nonempty, printable and have no surrounding whitespace. Paths use the same
case/separator/dot normalization for both evidence and imported door patterns.
Both door tables must be nonempty tuple/list collections of valid path patterns;
the authority's existing root globs `roles*` and `scopes*` are intentional
slash-less exceptions. Missing/malformed/duplicate table entries refuse
`gate_path`, including when a table is accidentally replaced by a plain string.
Duplicate JSON object keys at any depth and undecodable or excessively nested
JSON refuse `ci_pending` without a traceback. Decision tests block file,
environment and clock access inside the real parser/coverage dependency calls,
in addition to subprocess, network and verdict-post effects.

### Shadow merge decision slice 2: fail-closed boundaries

`required_checks` must include `ci-gate`, `select`, the live `ci_select.ALWAYS`
table (which includes `readme-clean`, mapped in `merge_batch_land.JOB_DISPLAY`
to `"Clean container: README 15-minute path"`) and every suite selected by the existing pure `ci_select.select()` policy
for `changed_paths`. The selector sees both literal and normalized paths so
case normalization cannot silently remove a required suite. Empty, trivial or
incomplete self-declared lists refuse `ci_pending`; each required check must
complete successfully on the exact head. Every supplied check still participates
in red/pending detection, even if it is not required. Invalid selector tables or
results refuse `ci_pending`; the policy is imported, not copied into the gate.

Slice 2 limit: this is a local repository-policy floor, not live GitHub branch
protection/ruleset discovery, workflow parsing or authenticated evidence
collection. Additional workflow jobs (including browser and platform jobs), live
required contexts, workflow/base provenance and completeness/freshness must be
established by the trusted future collector and included in `required_checks`.
No count or self-declared list proves those external facts. This shadow CLI
remains non-authoritative and must not be wired directly to unattended merges.

Both the public core boundary and the CLI catch unexpected validation/dependency
exceptions and return `REFUSE ci_pending facts unavailable or invalid`, without
exception text or a traceback. Malformed parser/coverage return values refuse
`seat_missing`. The CLI validates the decision's outcome, defined reason code,
single-line detail and exact GO head before printing exactly one result line.
The defined refusal codes remain `head_moved`, `ci_red`, `ci_pending`,
`seat_missing`, `seat_pinned`, `seat_family_is_writer`, `finding_open`,
`gate_path`, `tier_high`, `plan_key_mismatch`, `preflight_missing`, `stale_green`.

Evidence paths are literal: `*`, `?` and `[` refuse `gate_path` in PR paths or
`stale_green` in main-delta paths. Only imported door patterns may use globs.
Shared fixtures are registered in `tests/conftest.py`, with bounded support code
in `tests/_merge_gate_support.py`; neither test module imports the other. The
guards block subprocess entry points, `os.system`/`os.popen`, socket construction
and connection/server helpers, `urllib.request.urlopen` and verdict posting.
Real dependency calls retain the scoped file/environment/clock guards. Tests
isolate each live door table and verify the refusal disappears without it.

## Turn-budget hook development

The Bash guard checks explicit model arguments to Codex and OpenCode against the shared retired-model policy.

The Python `tools/hooks/context_guard.py` carries the AutoOS compaction scan in
`context_compaction.py` and `ready <handoff-path> [--reason cap|router|operator|planned]`.
Ready requires a sibling `<stem>.card.md` validated by PATH's `handoff-check`
(or executable `AUTOOS_HANDOFF_CHECK`; waits at most `HANDOFF_CHECK_TIMEOUT_S`, 60 s, and names a
timeout), copies the pair to `<stem>.ready-snapshot.md` files, records v2 hashes and snapshot paths, starts the
successor with `pg-spawnd session-lifecycle successor <marker>` (`AUTOOS_READY_SUCCESSOR_CMD`, `0` disables) and,
when no launcher starts, kicks the watchdog unless `AUTOOS_READY_KICK=0`. Once `<state_dir>/<session_id>.ready.json`
exists as a v2 marker for the calling `session_id`, `context_guard.py` (and
`ctx_guard_session.py`) registered on `PreToolUse` (matcher for all tools, `"*"`)
denies further tool calls—including subagent calls carrying `agent_id`—with
`hookSpecificOutput` (`permissionDecision: "deny"`, exit 0) naming the ready
timestamp and handoff path. Only a single Bash invocation with no env-assignment
prefixes, plain `python3`/`python` (or `/usr/bin/python3` / resolved `sys.executable`),
a script path resolving via `realpath` to the guard itself or
`$HOME/.local/share/plangraph/hooks/context_guard.py`, and the exact shape
`ready <path> [--reason <cap|router|operator|planned>]` or `status` is exempted so
a refused `ready` can be retried; missing, foreign-session, and corrupt markers allow
(fail open). When a v2 ready marker exists (for the session identified by a bounded
JSON prefix parse or `CLAUDE_CODE_SESSION_ID`, or any v2 marker in `<state_dir>` if
unidentified), oversized or unparsable stdin payloads fail closed with the same
PreToolUse deny output unless the prefix names a non-`PreToolUse` event; known
non-`PreToolUse` events keep failing open. In `ctx_guard_session.py`, `{"off": true}` (and attended leases) only
skip `PostToolUse` threshold guidance and do not disable `PreToolUse` denial. Tests
isolate state and mock the kick. The HANDOFF-NOW and HARD-CAP lines carry the absolute
command `python3 <guard path> ready <handoff>` (`ready_command`); `ctx_guard_session.py`
has no ready step and exits 2 naming that command when called with `ready` or `status`.
`tools/hooks/install_hooks.sh` copies the Python hooks by default. The installer
leaves harness settings to the operator. A session's fleet inbox is its role's file,
`<state>/inbox/<role>.jsonl` (`fleet_report.inbox_name`: a `<role>-NNNN` name loses its
counter); `fleet_report`, `fleet_inject` and the spawner's run completions all name it there. Register the
guarded missing-file wrapper on both `PreToolUse` (with an all-tools matcher) and
`PostToolUse` (using either `context_guard.py` or `ctx_guard_session.py`, not both):

```json
"PreToolUse": [
  {
    "matcher": "*",
    "hooks": [
      {
        "type": "command",
        "command": "sh -c 'test -f \"$1\" || exit 1; exec python3 \"$1\"' _ $HOME/.local/share/plangraph/hooks/context_guard.py"
      }
    ]
  }
]
```
`AUTOOS_CTX_*` and `autoos/ctx-guard` stay compatible; plangraph keeps calm,
path-free guidance and its safer parsing/subagent handling rather than push advice.
The scan cursor lives in sibling state directory `autoos/ctx-guard-scan`; rewrites
before the cursor are not detected (transcripts are append-only), and records over
1 MiB are skipped.

The standalone Rust `turn-budget-hook` lives in `rust/worker-core`, beside the
existing watchdog binaries. The default `tools/hooks/install_hooks.sh` mode
copies Python hooks; its `--git` mode installs the Rust Git hook.
Use `--session-rust` to install the session guard binary and include it in
`SHA256SUMS`. Register the Stop and PreToolUse commands separately using
`tools/hooks/install_hooks.sh --help`. The events and inputs are documented in
[Rust session guards](docs/rust-hooks.md#session-guards).
Build, registration examples, injectable state paths and the polling-recognition
boundary are documented in [Turn-budget hook](docs/turn-budget-hook.md).
Run its hermetic contracts with `cargo test --manifest-path rust/Cargo.toml -p
pg-worker-core --test turn_budget_hook --test turn_budget_poll --test
turn_budget_alert --test turn_budget_watchdog`. Tests never install hooks, read
live session state, or change permissions/settings files.

Python files already in flight are individually listed in
`tools/new_code_allowlist.txt` with reason `D-5847 in-flight`.

Local preflight tests compare the branch against origin/main, follow shared asset consumers, and refuse full-suite fallback. CI retains the full-suite selection path.

Local affected selection always includes the subprocess UTF-8 AST check and the
file-size, new-code language, and changelog/docs policy tests, even for docs-only
changes. Explicit `--within` restrictions still apply. CI-FAST-PATH fail fast
applies to stages, not sibling pytest shards: both pytest matrices finish all
shards, and any failing shard still fails `ci-gate`.

The standalone fresh-base admission carry is listed as D-5848 in
`tools/new_code_allowlist.txt` until the spawner Rust port.

Local selection includes named consumers and bounds the file list at 39. CI covers the wider set. Policy checks use origin/main when available, including inherited stack changes. Preflight clears the complete GIT_CONFIG namespace before selector launch.

Both pytest CI jobs validate collection once without `PYTEST_SHARD` on shard 0, using the PR
affected selection or the full CI suite. Empty individual shards remain
valid; a nonempty file selection that collects no tests fails the job. Local
preflight timeouts terminate the selector and its pytest descendants. Missing
`tools/preflight.py` refuses pushes to main.
Topic and tag pushes without preflight still run the scrub, ref and file-size gates.

The K1-R1 HEAD audit runtime is explicitly stdlib Python so the installer can copy
it outside the changing checkout; its narrow allowlist entry covers that requirement.

The generated example batch declares tier `none` for new decision-only items; the example builder preserves historical imported plan definitions and their stored tiers.

Gemini retirement regressions preserve historical record reads while checking request
admission and catalog filtering; AGY capability/witness activation requires evidence.

The 1,000-line tracked file budget is authorized by D-5840 (95a9ac34); legacy baseline ratchets still apply.

[Per-item checkpoint and status notes](docs/checkpoints/). Add new notes there, one file per item, rather than appending here.

Standalone Rust workspaces, including rust/worker, receive manifest-specific preflight checks.
Preflight selects changed crates and their transitive path dependents across workspaces;
the Temporal spike keeps its CI replay-only check and is skipped for unrelated workspace changes.

Worker preflight tests default to the CI test-only unjailed environment when no jail
configuration is supplied; explicit jail settings are preserved and other check commands are unaffected.

Rust test builds, including nested admission checks and Python placement fixtures, inherit `CARGO_TARGET_DIR`; keep the host shared target when it is configured.

Local worker preflight runs library and binary unit tests offline. CI runs the full worker suite, including Temporal-dependent integrations, through `ci-temporal`.
Affected tests for worker packages also use `ci-temporal` when Cargo addresses the package through the root workspace.

Install Git message validation with `tools/hooks/install_hooks.sh --git`
(using the shared host `CARGO_TARGET_DIR` and [compiler cache](docs/host-tools.md)). Non-merge commits require a strict
`Writer:` or `Hand-Edit:` trailer. See `docs/rust-hooks.md`.

Writer handoffs named `STATUS-*.txt` are ignored at every depth. Keep them
outside the checkout; the changelog/docs PR gate also rejects added status
notes, including forced additions and renames into that naming pattern.
The status-note check also inspects additions in every non-merge commit, so
adding and then deleting a note within the PR still fails.

The new-code language gate is implemented in Rust (`rust/pg-policy`), with the
existing Python command retained as a launcher. Added allowlist entries need
base-revision OPERATOR authority; D-5840 and D-5830 do not count. See
[the migration plan](docs/PY-TO-RUST-MIGRATION-PLAN.md) for the index and first ports.

The pre-push hook runs `git diff --check origin/main...head` on the committed
tree and checks commit trailers on `origin/main..head` before scrub and
preflight. The hook delegates open-PR discovery and the foreign-merge check
to `plangraph pre-push-open-pr`. The commit-gate helper uses the same command
in `--snapshot` mode with saved open and folded head lists. Offline pushes still
run the local trailer gate and report the skipped open-PR check. Whitespace
diagnostics show the path, line and Git rule. Refused pushes outside a native
writer run leave a private event for `plangraph oversight run --check friction.untracked`.
For a landing train re-push, keep the folded parts' head SHAs in the train PR's
part table. `merge_batch push` uses the batch's saved part heads for the first
push, before the batch PR exists. See [the commit gate](docs/ci-gate.md).

`tools/apply_batch.py --dry-run` delegates batch validation and preview to
`plangraph apply-batch-dry-run`. It uses the CLI on `PATH` or runs the checkout's
CLI through Cargo when the installed CLI is unavailable.

Review prompt builders use `src/plangraph/review/review_brief.md` through
`plangraph.review.prompt.render_brief`. Supply item context explicitly (the judge
CLI accepts `--context` JSON); missing fields remain visible as unavailable.
Fixed brief rules and output contracts precede `=== ITEM CONTEXT`; item-specific
content follows it so different items reuse the same prompt cache prefix.

Append-only ledger paths are declared once using `merge=union` in the root `.gitattributes` (currently the historical `CHANGELOG.md` ledger, retained for historical merges and releases; current PRs still need fragments). `tools/merge_batch.py build` reads these defaults from the fetched base and persists them for continue/recovery; `--union GLOB` adds extra paths. Union can preserve both old and reworded entries, so review its warnings. Do not apply union to reference docs: edit substantive documentation in place, and put checkpoint/status records in `docs/checkpoints/<ITEM>.md` without updating a central list. See the [append audit](docs/checkpoints/LE-APPEND-ONLY-DOCS-CONFLICT.md).

The `pg-mainff` Rust regression checks the keeper launch inventory against
`pyproject.toml`. Packaging metadata changes therefore select Rust CI through
`tools/ci_select.py` as well as the ordinary packaging checks.

The pre-push gate prints its hook checkout HEAD. A hook checkout missing commits
older than one day from `origin/main` refuses pushes and
prints a `pg-repo-sync --repo PATH` repair command. Sync discovers effective
`core.hooksPath` targets and symlinked hooks outside its normal roots; keep the
shared hook checkout on a clean main branch. Old cached upstream tips are
fetched before checking freshness; a failed refresh refuses the push. Changes to
gates on topic branches take effect in the shared hook checkout after merge and sync.

The new-code policy gate also scans test sources for portability hazards. Rust
`read_to_string` results must normalize CRLF before splitting on LF literals;
`.lines()` is already CRLF aware. The guard follows local bindings and aliases,
not cross-function data flow or macro expansions. Test sources must use temporary
or synthetic paths instead of literal `/home/<user>` paths, including fixtures.
When a test patches `os.environ` with `HOME`, set `USERPROFILE` in the same
patch so the fixture also redirects home lookup on Windows. The gate checks
keyword arguments and literal dictionary keys.
Rust Git fixtures can set both variables on a subprocess with
`git_test_support::set_fixture_home`.
Run it alone with `cargo run --manifest-path rust/Cargo.toml -p pg-policy --
--test-sources .`; `python3 tools/check_new_code_lang.py` runs it in fast checks
and CI. No allowlist is provided.

The native writer supplies a pinned base for the language and Class-Search
checks. When it has no prebuilt `PG_POLICY_BIN`, the gate builds `pg-policy`
from the checkout and runs those checks with that base.

The fleet Stop hook reads the commit SHA from plan-order's `DONE JOB-fix SHA`
report and verifies it against the checkout HEAD before calling the prebuilt
`pg-policy` from `PG_POLICY_BIN` or PATH. Launchers can also select a fix by
setting `PG_LESSON_FIX_COMMIT`. A missing or unverified Class-Search record
is filed as a LESSON-TO-GATE failure.

## Fast local CI (D-6054)

The Rust suite uses cacheable compiler outputs for both the warm-slot
preparation and the test command. A numbered slot also keeps its checkout so
Cargo can keep the fingerprints of unchanged crates across revisions.

Push preflight reports the revision used for its credential scrub and includes
the command and exception detail when a check family fails to start or prepare.
The [CI gate guide](docs/ci-gate.md) describes which upstream revision a main refresh uses.

Run `cargo run --manifest-path rust/Cargo.toml -p plangraph-cli -- fast-checks`
from a checkout. Use `--base <revision>` to override `origin/main`, or
`--plan --files <paths...>` to inspect fixture selection without executing checks.
The command delegates job selection to `tools/ci_select.py`, includes committed,
tracked local and untracked changes, and prints CI job booleans before its steps.
Use `--owned-worktree` for committed-head checks. It runs in a disposable
checkout and saves a receipt by commit SHA in shared Git state and its local receipt ref (`head`, `result green|red`, one `check` line per step, and a final `budget overrun wall_ns=<elapsed> limit_s=300` line when exceeded). A red or missing receipt refuses the push and the review. `affected_tests.py --run` ends with `AFFECTED rc= batches= failed=`; read that line, never a log tail. `plangraph wait ci|files` waits with a deadline.
It runs the four always-required tree guards, commit and whitespace gates,
affected Python tests with the existing full-suite refusal, and fmt/clippy/tests
for touched Rust crates and local reverse dependencies in their own workspaces.
The Rust test environment guard runs even when Python files were untouched,
checking that Rust-launched Python snippets have no pytest dependencies. Changed Rust
inputs with CRLF fail early with a normalization diagnostic. Worker tests use
the existing CI Temporal wrapper and require the Temporal CLI and protobuf tools.
Use a warm `CARGO_TARGET_DIR`; the profile does not install dependencies.
The fleet snapshot selection builds `pg-spawnd` from the checkout under the
Cargo pool lease before pytest. Fast checks and the native writer gate validate
Class-Search body lines in the commit range using `pg-policy`.
The affected and CI PostgreSQL test lists share the Rust backend classifier.
The `plangraph postgres-tests HEAD` command reads the CI inventory at the pinned revision.
Contract tests and designated Keeper tests retain their declared scope.
The import-based fallback excludes SQLite-only fixtures.
OpenHands profile sync uses the matching `pg-spawnd` build for private writes.
The batch and context hooks use `pg-spawnd` for their optional native inputs.
A non-Rust lane push can reuse a current cached policy executable even when
the shared target is at the build cap.
Each step and the total report wall seconds; exceeding 300 seconds emits a
warning and records the overrun in the receipt. The executed checks determine the verdict.
Affected tests and base replays run with context, session and Python path
overrides removed. To record a known base failure, use one `Fails-at-Base:`
commit trailer per pytest node, with the pinned base SHA followed by the node
ID. Fast checks print the replay command and its output from a disposable
checkout. A passing or unreproduced base failure rejects the claim, and the
affected tests must still pass on the proposed head.
This is the cheap local projection of CI; hosted browser, Postgres and Windows
runners remain CI responsibilities. A typical build host timing measurement is still
required before claiming that host's five-minute done criterion.

D-6054: OpenCode catalog integration tests use the shipped provider configuration
and existing Python rendering helpers. Their inputs are listed in `RUST_INPUTS`
so changes to catalog identities or rendering select the Rust CI suite.
Run `plangraph probe-ledger` from the checkout to read or update measured routing
availability. An unreadable or corrupt ledger refuses the command.

Notification smoke: `tools/smoke-run-exit-notify.sh` targets
`omniroute/cx-gpt-6.2-sol-medium` (D-6310).

Claude transcript census: see [usage and classification limits](docs/claude-census.md).

The GO-REQ key list (`tools/merge_batch_util.py` `go_key_block`) is generated from the `Plan-Item` trailers of the train's commits not on main; keys trailered only on `docs/checkpoints/**` print as `GO-DEFERRED [..]`. Check a GO row against it with `pg go-row check` (see `docs/KEEPER.md`).
If a legacy commit names the same item with a bare and a qualified trailer, the qualified key
is the one that appears in the GO row. An unpaired bare trailer names its commit in the refusal.

## Bash guard rules (`tools/hooks/bash_guard.py`)

The PreToolUse Bash guard (`tools/hooks/bash_guard.py` / `bash_guard_rules.py`)
denies:
- Unquoted heredocs carrying unescaped backticks or `$(...)`.
- `claude --bg`/`--background` or `claude -p`/`--print` commands with live
  double-quoted or unquoted command substitutions.
- Non-resume `claude --bg` / `--background` launches unconditionally (rule D-158;
  including `--bg=0` / `--background=0`, fail closed), so session names come from
  the fleet launcher counter (`Sessions` launches `claude` via Python subprocess,
  never through the Bash tool). `claude -p`/`--print`, `claude --bg --resume
  <uuid|hex>` / `-r <uuid|hex>` without `-n`/`--name`, `claude --resume`,
  `claude agents`, and `claude stop <id>` stay allowed.
- A while or until condition where a literal `pgrep -f` pattern can match the
  shell running the loop. Wait on the PID or unit, or use the background mode.
- Bare `pytest` / `cargo test` runs when host opt-in `pgtest-required` is present (`docs/TESTING.md`).
- A `cargo` build, check, test, clippy or run whose resolved target directory (through `cd`, `-C`,
  `--manifest-path`, `CARGO_TARGET_DIR`, `pgtest`, `env -C`, `env -S`, and Cargo
  `-C DIR` or `-CDIR`, including directory names with `=`) lies in a main checkout or
  `.claude/worktrees` (`docs/TESTING.md`).

## Skill lint (`tools/skill-rules.py`)

`python3 tools/skill-rules.py lint` fails when a skill markdown file passes 500
lines, a `SKILL.md` lacks frontmatter, or any skill text names a path under the
retired routing folder. Skills read site values from the router
config keys they name, never from absolute paths.

`tools/apply_batch.py` also accepts a role-l1 token that holds a router-written apply grant
(`pg grant-apply NAME PROJECT`); the keeper refuses any key outside the granted projects and posts
one `granted_apply` report line per applied batch to `routing`.

When developing an apply batch, use `--dry-run` to check its shape and run the
checkout's Keeper definition-text guards without contacting Keeper. Use
`--dry-run --preview` to check the batch against current Keeper state. Split
large atomic batches into dependency-closed groups of at most 100 operations.
If a mutation reports an unknown outcome, reconcile its operation fingerprint
against Keeper history before retrying. [Batch reference](docs/BATCH.md)

The Bash and context guards have a fail-closed fleet registration and an
isolated missing-file, crash, and timeout fixture. [Guard hooks](docs/guard-hooks.md)

The SQLite brief-stats script was retired with the PostgreSQL test port.
Use the Keeper's authenticated `plangraph keeper brief-stats` read command.

Run `cargo test -p pg-worker-core --test pilot_preflight` from `rust/` to
verify the Temporal pilot preparation command. See the installation and setup
requirements in [Setup](docs/setup.md#temporal-pilot-preparation).
