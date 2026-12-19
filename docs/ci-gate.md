# CI gate

`tests.yml` runs on every pull request to `main`, every push to `main`, a merge queue event and manual dispatch; there is no scheduled run.

An edit confined to the title or description runs the base-pinned commit policy as
`ci-pr-description` in a concurrency group unique to that workflow run. The policy still
reads the edited title and description for Plan-Item coverage. The required `ci-gate` result
and any running tests are preserved. An edit that changes the base follows normal CI,
even when it also updates the title or description. Exact-head CI readers use the
run's metadata marker and its attempt's job names to exclude metadata checks from
test proof and rerun accounting. An unconfirmed run cannot supply green CI evidence.

An ordinary draft `lane/*` run starts only the literal `ci-gate` job. Its
`Draft lane without test proof` step runs without checkout, commit-policy
execution, selected suites, or a `ci-full` status. The run is titled
`Draft lane check <run-id>`. The CI wait, failure watcher, and legacy lander
exclude it only with the exact Actions attempt's successful witness and skipped
suites. A missing or contradictory witness withholds CI evidence. A draft lane
title or description edit still uses `ci-pr-description`, and a base edit takes
the ordinary suites and gate path. A manually imported timing report is outside
this admission check.

The three Temporal CLI consumers share a SHA-pinned cache action keyed by OS, architecture and CLI version; cache misses retain the archive SHA-256 check and retry downloads across a six-minute window.

Native fast checks run `pg-policy --fast-check --base REV` through Cargo.
Cargo tracks changes in local dependencies, including retirement rules in
worker-core. The command runs the test-source guard, language and retirement
policy, and Class-Search validation for the supplied range.

The `select` job (`plangraph ci select`) maps changed paths to the suites `pytest`, `pytest-postgres`, `rust`, `rust-worker`, `rust-spike` and `browser`; `scrub`, `file-size`, `new-code-lang` and `changelog-docs` run on every change. The hosted workflow runs Windows legs only for historical bases whose Python gate requires them. Unknown paths, or a change under `.github/`, `requirements-ci.txt`, or the legacy selector path, run every suite; a docs-only change runs only those four fast jobs and `ci-gate`, except a Rust input under `docs/` (`RUST_INPUTS`, for example `docs/flow-watchdog.md`), which also selects `rust`. A change only under `.github/workflows/` selects `pytest` and `rust`. An explicit `--full` selects every suite even with an event such as `workflow_dispatch`. The CI Rust command owns the repository input list. A draft `lane/*` pull request, and a title or body edit, skip `select` through the `if:` at `tests.yml:36`.

GitHub merge groups select the full suite with `plangraph ci select --full`
against the queue candidate. The required `ci-gate` verifies the job rollup
with the comparison-base policy and requires a fresh, full-workspace
selection for the merge group. The [queue CI spec](specs/CI-RUNS-ONCE-PER-TREE.md)
describes the selector outputs and acceptance checks.

For a same-repository pull request targeting the default branch, `select`
first tries to reuse a verified `workflow_dispatch` full run on the exact
head and workflow blob (D-7162). It records the run, attempt and blob for
`ci-gate`. When proof is missing or stale, the regular event selector applies.
It selects full CI for a `land/train-*` head or a PR labelled `ci-full`
targeting `main`, with `land-part` taking precedence. Manual dispatches use
the same event selector and request the full tier on train and batch refs.
`land` accepts a verified dispatch on the exact head and records its attempts.
The affected tier uses the PR diff or the push to `main` from
`github.event.before` to `github.sha`. The Python jobs run
`tools/affected_tests.py --base <select base>`, and `rust-lint` applies Clippy
to the packages named by `rust-packages`. The `rust` job replays affected
tests or builds the full-run nextest archive. An empty package list uses the
whole workspace. Historical bases retain separate Windows jobs for
`pg-spawnd` and `pg-worker-core`.

Skill text (`skills/**/*.md` and `skills/<name>/evals/evals.json`) selects only `pytest`, whose affected run picks the skill tests; the skills that Rust embeds keep their Rust jobs, and a skill eval file beside any non-text path runs the full suite. A push to `main` of a merge commit whose first-parent diff (renames split into delete and add) is only skill text and Markdown that no Rust, worker, unit or CI check reads runs the fast jobs only and reports `tested=true` with evidence `text-only merge`; any other path runs the affected selection (D-7122).

Changes to `.mcp.json` or the batch-writer procedures select Rust CI. The `pg-policy` configuration tests read both files.

A rerun replaces the general Python shard telemetry and PostgreSQL fixture
artifacts so downstream jobs can download them by the published names.

On self-hosted Linux runners (`CI_SELF_HOSTED=1` with `CI_LINUX_RUNNER_LABELS`, same condition as `runs-on`), the `rust`, `rust-worker` and `rust-spike` jobs set `CARGO_BUILD_JOBS` to the runner CPU count, build into a `CARGO_TARGET_DIR` and skip the `actions/cache` restore and save. Only a `push` to the default branch uses the persistent dir `$HOME/cargo-target/<repository>/<job>/<hash of the job's Cargo.lock and Cargo.toml files>` (keyed by the slot's OS user, since runners are single-use and the runner name changes every job); every other run, including same-repo pull requests, builds into an empty per-run dir under `RUNNER_TEMP`, so a pull request cannot plant artifacts that later main builds execute. The job's `CARGO_BUILD_JOBS` and `CARGO_TARGET_DIR` come only from `$GITHUB_ENV` steps (self-hosted or hosted), never from job-level `env`. The fork exclusion in the gate is expression-only and a fork pull request runs the workflow from its own merge commit, so it relies on the repository setting "Require approval for all outside collaborators' workflow runs" being on. `RUST_TEST_THREADS` is set to 8 there to avoid launch-test flakes on many-CPU runners. Directories of older hashes are deleted first, then the job's directory is deleted when it exceeds `vars.CI_CARGO_TARGET_CAP_GB` (default 40 GB; a non-numeric value counts as 40). `PG_JAIL_BIN` and the admission-guard target follow `CARGO_TARGET_DIR`. Hosted runners keep `CARGO_BUILD_JOBS=4` and the cache unchanged.

The `ci-gate` job fails if any selected suite failed, was skipped, or was cancelled.

The verdict and dispatch reuse proof use the comparison base’s CI policy.
Bases containing the Rust port build the pinned CLI in a separate directory.
For an older base the job extracts its historical Python policy from Git.
Local preflight and landing callers pass facts to the Rust CI CLI. The part
entry command uses the test interpreter selected by the caller and reads
the affected Python inventory through the existing affected-test tool.
Both train join entry selectors use the cut gate's pinned Git environment and
share the limit of 40 lines from the end of combined output on failure.
The affected-test runner exports the checkout-built policy CLI for Keeper and
standalone routing tests. The clean-container README job uses the same fleet
helper binaries to run the documented check before it attaches evidence.
Push preflight reports the commit used for its scrub. When the pushed range merges
known upstream history, the scrub compares with the merge base of the proposed
head and `origin/main`. A family that fails to prepare or run reports its command
context and the scrubbed exception text.

Run `plangraph ci select --files PATH...` from the repository root to inspect the Rust
selector. Its Rust tests check the input registry against the live tree and compare
the selector against a saved Python decision for each path in the pre-port tree.
The golden test records intentional Rust coverage additions by path and
preserves the other suite flags from the saved decision.
Python inputs used by Rust select `rust` alongside both Python suites. These
include the planner seats module for native review routing, the Keeper API and
store modules used by apply-batch and GO verification, and the apply-batch
entry point and its atomic and transport helpers.
The workflow test that audits Python inputs uses the `plangraph` binary from its Cargo
build or nextest archive, keeping the audit independent of any Cargo build at runtime.
Changes to the remote prompt test, its shared CLI fixture, or the pytest deadline hooks
select Rust CI for the entry test that checks build sharing during pytest setup.
A change to `catalog/review-leg-limits.json` selects Rust checks because
`pg-worker-core` embeds that catalog.
Changes to `tests/fixtures/go_row_prefixes.json` select Rust checks for the
GO verifier's parser parity test.
The Rust selector also covers `.mcp.json` and the batch-writer procedures, which
the policy tests read to validate MCP registrations and base failure trailers.
Changes to `deploy/omniroute/README.md` and
`docs/specs/TRAIN-SELECTION-MODEL.tree.tsv` also select Rust checks because the
gateway cutover and train model tests embed those files.
The Rust gate command accepts a GitHub Actions needs object through
`plangraph ci gate --needs JSON`. The Rust workflow commands also support
`run-affected-rust --family FAMILY`, which reads Cargo argv arrays on stdin,
`ci-full` for matching-tree evidence, and `reuse-full` for a verified dispatch.
The workflow command tests check that landing evidence selects only the fast jobs
for a matching push, and that the dispatch workflow blob reported by GitHub
matches the blob at the comparison base.
The workflow's `rust-packages` output contains workspace members. Part-entry
checks address standalone crates through their own Cargo manifests.
The native PostgreSQL entry runner reads its test inventory from the pinned Git
tree and includes the checkout's `tests/contract` directory when present. An empty
inventory fails selection for that class.

The large-review prompt regression runs in the Linux Rust workspace job. It
uses the checkout-built `plangraph` policy CLI and verifies that a real reviewer
process receives the full prompt over stdin. Changes to the spawner or review
launch inputs select the Cargo integration target. Unrelated crate changes
such as `pg-train-model` omit that target.
For a direct local run, build the CLI first with
`cargo build -p plangraph-cli --bin plangraph` in `rust/`, then run
`cargo test -p pg-spawnd --test review_prompt_argv_limit`.

A non-doc change satisfies the changelog check with a new or edited direct-child `changelog.d/<ITEM-KEY>.md` fragment that adds an entry line against the merge-base (excluding README.md). Ordinary PRs must not edit `CHANGELOG.md`, even for docs-only changes or with a skip trailer. `tools/changelog_fold.py` folds fragments in a release commit recognized by a nonempty `Release: <version or description>` trailer in its final trailer paragraph. CI and the Rust writer gate check each commit, including merge-resolution edits.

List each `.docs-map` source pattern once and separate its alternative documents
with commas. The maintained-docs test checks for repeated patterns because each
matching rule creates its own documentation requirement.

Branch protection on `main` requires only the `ci-gate` check — no review requirement, admins not enforced. Rollback: delete the protection.

A `Commit trailers` step (`tools/ci_commit_gate.py`) checks each PR commit for a non-Claude `Writer:` trailer — the Writer may name a Claude model only as `claude-<model> <run|session|uuid id> [(note)]` (shape-only check; `claude-<model>` and the run-hex id are lowercase only, a uuid may be any case; the optional note is one parenthesised span that may not contain `)` (so no nested parens), a newline, or a second `Writer:` marker in any case) — and a `Test-Removal:` trailer when tests are removed. Exempt shas are listed in `tools/ci_commit_exempt.txt`.

## Early policy job

The `new-code-lang` job runs the base-pinned commit trailer check on pull
requests and pushes beside the suites. Full pull requests also check migration
declarations there. The required gate retains its policy checks for runs that
did not complete early policy, including the title and description check.

## Changelog and documentation policy

The `changelog-docs` job builds `pg-policy` from the checked-out revision and checks `merge-base(base, head)..head`. It validates committed `docs-map.d/` fragments at both ends, enforces the earlier date, and checks every matching rule independently. An undated legacy map enforces immediately. An updated shared Cargo manifest or lock uses the head rules. Added per-item area docs still satisfy their corresponding shared references. Merge queue checks validate the combined candidate. The shadow merge gate collects the required jobs and protected-path matcher from Rust before its offline decision. A change to `.docs-map` or `docs-map.d/` fails the protected-path check even when the required jobs are green.

Preflight uses the Rust policy cache key for `pg-policy`. It incorporates workspace and Cargo configuration files, shared checker sources, and the policy crate. If preflight cannot resolve the key, it reports a named policy build failure and runs the independent checks. The cache fixture publishes an old executable with the shared fixture writer and checks that preflight stops selecting it when a build input changes.

The coverage inventory `docs-map.d/unmapped.json` lists existing unmapped source paths. New coverage gaps fail with the source path, and the summary shows the remaining inventory count. The Rust writer commit gate checks the proposed commit tree and the pre-push compatibility entry point forwards to the same checker.

## Where CI time goes

Measured from the 485 runs of `tests.yml` created 2026-11-21 00:07Z to 2026-11-28 03:15Z (GitHub API runs 44841710542 to 46101977982, job rows per run; wall = run start to last update). Every job ran on a GitHub-hosted runner (`ubuntu-24.04` 7196 jobs, `windows-latest` 459): the repository variables `CI_SELF_HOSTED`, `CI_SELF_HOSTED_WIN` and `LAND_CREATOR_ID` are unset on 2026-11-28 (only the two `*_LABELS` variables exist), so the self-hosted paragraph below and the `tested-ff` push shortcut in `ci_select.py` do not apply today.

| Event | Runs | Median wall | p90 wall | Job-minutes | Share of full job set |
|---|---|---|---|---|---|
| pull_request | 402 | 15.4 min | 23.6 min | 32168 | 324 of 402 ran 14 or more jobs |
| push (main) | 67 | 15.2 min | 20.1 min | 6984 | 67 of 67 full |
| schedule | 7 | 15.8 min | 17.8 min | 684 | 7 of 7 full |
| workflow_dispatch | 9 | 14.1 min | 26.7 min | 928 | 9 of 9 full |

Total 40764 job-minutes. Queue wait is small (median 0.05 min from run creation to first job start, p90 0.87 min); wall time is run time. Pull request outcome: 204 success, 118 failure, 79 cancelled (20 percent, 1725 job-minutes in cancelled jobs), 25 runs are reruns (attempt above 1).

Top jobs by total minutes (median / p90 minutes per run):

| Job | Job-minutes | Median | p90 |
|---|---|---|---|
| Rust workspace on Linux | 6682 | 13.9 | 20.4 |
| Rust spawner and worker core tests on Windows | 5157 | 11.8 | 17.1 |
| Rust worker crate | 4522 | 11.1 | 15.7 |
| Python SQLite keeper, 3 shards | 12489 | 9.5 | 13.8 |
| Python Postgres keeper, 3 shards | 9018 | 5.9 to 7.6 | 10.5 |

The Python jobs (SQLite plus Postgres, six shards) are 53 percent of all minutes, the three Rust jobs 40 percent. The critical path of a full run is the Rust Linux job (14 min), so shards do not shorten the wall time.

Duplicate and wasted work:

- Landing trains: 148 `land/*` pull request runs (27 percent of minutes): 60 success (6051 min), 39 failure (3641 min), 49 cancelled (1419 min). Only 41 percent of train runs end green.
- Every merge repeats the train's full run on the push to `main`: 67 pushes, 6984 job-minutes (17 percent of all), median 99.5 job-minutes each, about 2 minutes of them in the fast jobs. Pushes per day: 3 to 16.
- Non-draft `lane/*` pull requests: 157 of 179 runs ran 14 or more jobs (88 percent), 15284 minutes. A changed `src/`, `tools/` or `tests/` path selects both Python suites, and any `rust/` path selects both Python suites too, so an affected selection is near the full set.
- Windows runs on 496 job rows (5157 minutes, 13 percent): it follows `rust`, so every `rust/` and Rust-input path pays 12 minutes.
- Repeat runs: 356 distinct pull request head shas, 37 of them with more than one run (46 extra runs, 11 percent); 255 branches averaged 1.58 runs, 26 branches ran three or more.
- Failed runs: 118 of 402 pull request runs (29 percent); `ci-gate` is the failing job in 130 job rows, behind it the Postgres shards (55), Rust Linux (48), Windows (41) and the SQLite shards (97).

Selection check (`python3 tools/ci_select.py select --files ...`): `docs/` and `*.md` select nothing, except the Rust inputs in `RUST_INPUTS` (`docs/flow-watchdog.md` selects `rust`); `skills/*/SKILL.md` selects `pytest`, plus `rust` for a skill that Rust embeds (`skills/batch-writer/SKILL.md`); `skills/*/evals/evals.json` alone selects `pytest`, and every suite with `full=true` beside a non-text path (D-7122); `tools/ci_select.py` selects every suite; `rust/plangraph-cli/**` selects `pytest`, `pytest-postgres` and `rust` (and Windows); `src/plangraph/**` or `tests/**` selects `pytest` and `pytest-postgres`.

The Rust input inventory includes the MCP configuration and the batch writer
procedures that the repository configuration tests embed. Editing the
procedures selects both `pytest` and `rust`.

The OmniRoute deployment guide and train selection model write set also
select Rust checks because Rust fixtures embed both files.

The fleet snapshot test also selects Rust because the fast-checks fixture uses
its path to exercise the spawner prebuild selection.

## Known limits of the commit gate

- Gate-Edit and Test-Removal ids are checked for shape (D-<digits>) only, not against the decision log.
- The first push of a new ref (all-zero before sha) is not gated, a pull request into main still is.
- Merge commits are skipped for the Writer and test rules, their parent commits are checked. A merge that edits a gate file itself (a conflict resolved in `.github/workflows/*`, seen in its combined diff or in the conflict list of its two parents, so keeping one side whole counts too) needs its own `Gate-Edit: D-<digits>` trailer; a clean main-into-lane merge does not. The pre-push hook and the CI step run this, and `merge_batch build` runs the workflow Gate-Edit check on every PR head before it builds.
- The pre-push open-PR check identifies the pushed branch's own PR by the same-repository head branch and the remote tip. For landing trains and batch branches it reads the part table in that PR's body and accepts matching heads that are already in the pushed history. A batch can also use the PR numbers and heads recorded by `merge_batch`, including on its first push. Foreign open PRs still participate in the merge check.
- The Writer may name a Claude model only as `claude-<model> <run|session|uuid id> [(note)]` (shape-only check; `claude-<model>` and the run-hex id are lowercase only, a uuid may be any case; the optional note is one parenthesised span that may not contain `)` (so no nested parens), a newline, or a second `Writer:` marker in any case); the Claude marker list otherwise matches the Writer value by substring and relies on the writer naming itself.
- Copies of gate files under other names are not path-matched (only suffix variants such as .bak are).
- Test removal is detected by name in files whose path looks like a test (tests/ directories, test_* files, *_test.* and *.test.*/*.spec.* files), unconventional locations and deleted conftest.py fixtures are not detected.
- The ci-gate step wiring is checked by tools/gate_wiring_check.py, which the merger runs before merging (it compares the ci-gate job and triggers with the base and demands a Gate-Edit trailer, in the trailer block, on every commit that touches the workflow file; it cannot verify the id).
- Hand-Edit commits are capped at 50 changed lines (interim ceiling, operator 2026-10-25), may not touch the auth/door surface and are listed in the gate log.
- For a Writer-trailer commit the gate checks the trailer text, not that a writer really ran.

`ci_commit_gate.py check --base BASE --head HEAD --item-text PART.txt` warns
for each keeper key named in a UTF-8 part/PR description but absent from writer
commit `Plan-Item` trailers in BASE..HEAD. In GitHub CI the PR title and body
come from `GITHUB_EVENT_PATH`; local callers supply `--item-text`. Coverage is
advisory: missing keys print warnings, while unreadable text or Git failures
fail the check. The policy runs in Rust (`pg-policy --plan-item-trailers BASE HEAD`)
and requires Cargo. Use a trailer per fixed key, including subitems of a parent;
legacy `Closes:` tokens and merge-only trailers do not count. Named references
that the PR does not fix can also warn and should be checked by the reviewer.

### Keeper key membership

`pg-policy --known-plan-item-keys BASE HEAD` refuses a final `Plan-Item` or
`Plan-Item-Part` trailer whose full key is absent from the inventory. It prints
the commit SHA, trailer name and unknown key. Locally, point
`PLANGRAPH_KEEPER_SNAPSHOT` at a trusted keeper JSON snapshot. The local
new-code policy also runs the membership check when an inventory is configured.
`PLANGRAPH_KEEPER_KEYS` accepts a configured list with one full key per line.

## Job display names and redundancy audit

Job ids in `tests.yml` stay fixed (`needs`, `tools/ci_select.py` outputs and `tools/dell_ci_jobs.py` use them). The `name:` of each job is what a pull request lists and what the check-run API reports; `ci-gate` keeps its name because branch protection uses that context. `tests/test_ci_job_names.py` fails when a job has no display name, two jobs share one, or `tools/merge_batch_land.py` (`JOB_DISPLAY`, `SHARD_DISPLAY`) disagrees with the workflow. Shard numbers in the names count from 1.

Audit of what a full run executes (no job was merged or re-wired; that needs a router row). A test is marked duplicate only when it runs twice on the same store, platform and toolchain.

| Job id | Display name | Runs | Same-store/platform duplicate |
| --- | --- | --- | --- |
| `select` | Select suites for this change | `tools/ci_select.py` | none |
| `scrub` | Public scrub: no private names or secrets | scrub tool | none |
| `file-size` | File size limit (1,000 lines) | `tools/check_file_size.py` | none |
| `new-code-lang` | New code is Rust | `tools/check_new_code_lang.py` | none |
| `changelog-docs` | Changelog fragment and docs | `pg-policy --check-changelog-docs` | none |
| `pytest` | Python tests, general (shard N of M) | General Python tests across four full-run shards. Browser and keeper storage tests have separate jobs. | none |
| `pytest-postgres` | Python tests, Postgres keeper: contract and storage (shard N of M) | Keeper contracts and storage tests, including `test_keeper_pg_*`, `test_projector_ddl` and `test_worker_claim`, on PostgreSQL. | none |
| `browser` | UI tests in headless Chromium | `tests/browser` (excluded from `pytest`) | none |
| `rust` | Rust workspace on Linux: fmt, clippy, tests | replays affected Rust tests or builds the shared nextest archive for the full run | none |
| `rust-lint` | Rust lint: fmt and clippy | runs formatting and Clippy when Rust is selected, including affected runs | none |
| `rust-cross` | Rust cross check and doc tests | runs cross-target checks and doctests alongside the archive and lint jobs | none |
| `rust-test` | Rust workspace tests (shard N of 3) | nextest hash partitions for the full workspace, slices for package-scoped runs, and `native_writer` under Python 3.14 on the first leg | Fast-check integration tests use the pinned pytest environment. `pg-spawnd --test native_writer` runs in the workspace test (Python 3.12) and again (Python 3.14). |
| `rust-windows` | Rust spawner and worker core tests on Windows | `cargo test -p pg-spawnd`, `-p pg-worker-core` | runs crates also tested by `rust`, on Windows: different platform |
| `rust-worker` | Rust worker crate (two matrix jobs) | partition 1 runs fmt, Clippy and tests. Partition 2 runs tests on full runs. Affected runs replay the selected worker tests in partition 1. | none |
| `rust-spike` | Rust replay spike tests | `rust/spikes/temporal-spike` replay test | none |
| `ci-gate` | ci-gate | aggregates the jobs above | none |


## Language policy comparison base

The Rust language gate uses the first available base in this order.

1. The `--base` argument.
2. `NEWCODE_BASE`, set explicitly by CI and preflight.
3. `CLASS_SEARCH_BASE`, the range pin supplied by the native writer and fast checks.
4. `origin/main`.

The gate reads operator grants from the merge base of the selected range. This
keeps the native writer's language and Class-Search checks on the same admitted
range even when the train has moved ahead of public main.

The changed-line check takes effect once the comparison base contains the
policy (D-7209). It checks the net diff so a later commit can remove a refused
addition. Both checks classify source using its suffix or the interpreter in
the committed shebang of a text prefix. The added-file check also runs on the
range that installs the policy. Deletions pass.

### Python port call

Each surviving Python addition is attributed to its originating commit.
When a rename carries a line from before the comparison base, the commit that
introduced it at the new path supplies its authorization. Edits from within
the range still require their own authorization after a rename.
The commit requires a `Python-Edit: D-id reason` trailer with an
operator decision from the base, or a `Python-Edit: port capability` trailer on
a commit that deletes existing Python and adds exactly one Python line calling
the declared Plangraph subcommand. The command can receive runtime values,
including names, attribute reads, f-strings and unpacked argument lists. The
handoff can pass input on stdin, decode JSON from stdout, or use the result
in the supported placement and cleanup conditions. The language gate checks
the command, the allowed value reads and transport options, and the enclosing
statement. The review effort handoff may suppress transport and input errors
while assigning its optional record field. For two-parent merges, the port
check measures the resolution against Git's automatic merge.

Other blocked source extensions require net deletions or a matching allowlist
entry backed by an operator decision from the base.

### Python port cleanup

A Rust port declares each legacy module with a `Ported-From: path/to/module.py`
commit trailer. The range gate checks the final batch tree, so a follow-up commit
in the same batch may perform the deletion. It checks tests that directly import
the module, conventionally named pytest files, and any additional file identified
with `Ported-Test: path/to/test_file.py`. Declare tests that exercise the capability
indirectly with `Ported-Test`. Port their coverage to Rust before deleting them.

If existing production callers still need the module, list each retained caller
with `Port-Caller: path/to/caller.py`. The gate checks those paths against the
imports at the batch tip. Only production callers qualify for this exception.
The import scan includes literal calls through `importlib` or `builtins`,
import aliases, adjacent or added string literals, and relative imports with
an explicit package. It also resolves imports of a sibling script and relative
imports of a package initializer. The check infers paths from Python edits in new
commits marked `Python-Edit: port …` or `Python-Edit: D-7215 …` once their parent
contains the cleanup policy. The gate rejects a net increase in committed `.py`
lines once the policy is present at the comparison base.

From `rust/`, run `cargo run -p pg-policy -- --python-ports` to list
the tracked Rust counterparts declared in `rust/pg-policy/python-port-inventory.tsv`
and the corresponding Python files still present at HEAD. Where the overlap covers one
capability in a larger module or test file, finish migrating its other callers
before deletion.

## Merge candidate checks before queueing

Fetch `origin/main` in the checkout of the exact pull request head. Run the lane gate for
the commits it introduces and check the merge candidate in a detached checkout.

```sh
git fetch origin main
plangraph fast-checks --lane --owned-worktree
plangraph fast-checks --merge-candidate --owned-worktree
plangraph fast-checks --require-merge-candidate "$(git rev-parse HEAD)"
```

The candidate receipt records the pull request head, main SHA, merged tree ID, and results
of `cargo fmt --all --check`, workspace Clippy with `-D warnings`, and workspace tests
with `--no-fail-fast`. Verify it immediately before offering the pull request to the queue.
The verifier reads main from origin at admission and refuses stale evidence or a failed
command. The legacy `land` path passes `--base BASE` with the train's frozen base.
For this form, the verifier applies when the base commit contains the Rust or legacy
Python CI selector.
If main advances, refresh the candidate and lane receipts against the new main SHA so
the file-size ratchet uses the current baseline.

## Changed-test replay for the legacy Python batch builder

The Windows replay planner invokes `plangraph windows-ci-commands` through the
batch runner. An unavailable CLI is reported as a batch refusal.

For new work, use the [pull request and merge queue rules](../AGENTS.md#branches-and-landing).
The receipt commands here describe the legacy builder.

`python3 tools/merge_batch.py build` requires five consistent observations of each applicable changed test in addition
to the part's hosted Tests run and successful `ci-gate`. Use the declared parent head as a stacked part's comparison
base. Use the fetched protected-branch head for an independent part. The receipt records the fork point
(`git merge-base BASE PART_SHA`), so it stays valid when main moves on: a part behind main is neither re-merged nor
replayed again before it enters a train. Generate separate receipts on the hosts and in
the environments selected by the part's changes.

```sh
plangraph ci entry-set --base BASE_SHA --head PART_SHA --replay --environment default
```

The replay uses a detached checkout of `PART_SHA`. It runs changed Python test files and Rust test functions whose
lines changed, following edited renames to their destination. Linux runs `default`, `postgres` (with `PG_DSN`), and
`browser`. The `windows` replay runs on native Windows and uses the Rust packages selected by the Windows CI job.
The builder compares the receipt's base, head, environment, and selected inventory to its own Git calculation.
A test skipped consistently in its environment counts as inapplicable. A missing observation, consistent failure,
or a mix of results refuses readiness. Mixed pass, fail, or skip outcomes are reported as `FLAKY`.

The producer and builder use the same `PLANGRAPH_TELEMETRY_DIR` (default `~/.local/share/plangraph/telemetry`).
For a replay on another host, place its receipt and preserved evidence in the builder's telemetry store.
Below `entry-replay/PART_SHA`, `ENVIRONMENT.json` is the latest receipt. Each replay keeps its own receipt
and separate stdout and stderr files. Their paths in the receipt are relative to the part directory.
An empty applicable inventory
needs no replay. The ordinary `entry-set --run` and hosted CI checks remain required where already selected.

`plangraph ci entry-set --run` selects Cargo packages by their owning manifest,
including standalone crates nested under workspace members. A Python tool change
can also select the Rust integration tests that reference it. Changes to
`tools/merge_batch_plan.py` select Rust because the entry replay calls that tool.
The selector also tracks the documentation and routing data checked by Rust
integration tests.

Python CI callers use a configured CLI when one is supplied. Otherwise Cargo
validates the CLI for the current checkout before serving policy requests. The
landing-mode fixture uses `plangraph ci executable` to pass an absolute path to
its isolated subprocesses. The command reports the running CLI when
`PLANGRAPH_TEST_CLI` is set, then falls back to `PLANGRAPH_CI_BIN` or the CLI
built by the shared fixture.
Local fast checks build the checkout's policy CLI before retrying earlier pytest
failures and pass that executable to both the retries and the affected tests.
The Windows spawner job stages its policy executable outside Cargo's target
directory so Rust and Python tests can use it during concurrent Cargo relinks.
Affected merge-build tests use the same checkout-built spawner helper as fleet
snapshot tests to launch the landing journal.

## Python dependencies

GitHub Actions and the Dell jobs install wheels from `requirements-ci.txt`
with hash checking enabled. The lock includes platform-specific and indirect
dependencies. Dependabot groups weekly lock updates into one pull request so
that pytest and pytest-xdist are tested together. Use `plangraph setup apply
--component ci-dependencies` to install the lock in an active local virtual
environment.

The clean README container imports the candidate directly from its checkout
after installing the same locked dependencies.

The Python integration jobs use `pg-spawnd` and `plangraph` from the workflow's
exact-tree helper artifact. If the artifact is unavailable, each job builds
both binaries from its checkout before running pytest.

### Retirement rules

`configuration/retired.toml` names each retirement, its decision and date, Git
search patterns, search paths and allowed counts per file. The policy checks
committed revisions. It refuses newly matching lines, raised allowances and
changes that remove or weaken an existing row. Existing matches can be removed
and the corresponding allowances reduced. The PostgreSQL keeper collection
hook may name individual tests with reasons. The policy refuses new hooks that
read test source to decide whether to skip an entire file.

The Rust workflow rules exercise the setup action's pin extraction with
alternate checkout pins and examine shell commands passed to bounded-step.

### Pytest collection policy

The policy check rejects new whole-file content reads by `pytest_ignore_collect`,
including hooks defined conditionally and reads delegated to module-level helpers.
Use individually named skips with reasons for tests that need an exception.
