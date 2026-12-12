# CI watch

Run `plangraph ci-watch` from a plangraph checkout with authenticated `gh` on PATH.
It scans completed `tests.yml` runs, paginates open PRs and jobs, reads one page
(100 newest) of runs per main branch or open PR head, and takes only the newest completed run per open PR head/event or main branch/event.
PR runs must match the current open PR head SHA. Successful newest runs suppress
older failures. Closed PRs, drafts and `CI probe:` PRs are excluded. Batch
failures reach the writer recorded in `owners.json`. Other PR failures stay
in the local task ledger. Each pass sweeps older tracked PR items before
scanning. The sweep closes items when their PR merges, closes, becomes a draft,
probe or train, or moves beyond the failing SHA. For merged PRs an explicit
GO decision in the merge subject is included in the keeper cancellation reason.
The repository comes from origin.
Run queries are capped at one page (newest first), so API use is one call per
open PR head plus one for main and does not grow with run history.

`--dry-run` prints proposed actions without writing state, rerunning jobs or
calling keeper. `--keeper` creates priority 10 lanes for main failures under
`plangraph:MAIN-CI-HEALTH` using the keeper CLI's `PG_URL` and `PG_TOKEN_FILE`.
The CLI loads `~/.config/plangraph/plangraph.env` (or `PLANGRAPH_ENV_FILE`);
process environment overrides file values. The token must be allowed to create
lanes in plangraph and attach them to the active MAIN-CI-HEALTH parent. A missing
or terminal parent is reported; ci-watch never changes that parent. Keeper
uses its project default review tier. Keeper outages leave tasks locally
for the next invocation to retry; delivery errors never stop other local tasks.
Unavailable logs/jobs produce fallback tasks, and refused reruns escalate to tasks.
Retryable delivery failures return exit 2 after all local tasks are saved and
printed. Permanent CI-FIX create refusals emit one line with the keeper reason
and record it in `create-refusals.json`. The timer can finish successfully
while a refused task remains local.
Definitions have Why:/How: descriptions bounded to keeper's 200/2000-character
title and description limits and credential guard. Keeper receives bounded,
scrubbed copies; the full versions of test IDs and excerpts stay local.

State is in `~/.local/state/plangraph/ci-watch/`. The `tasks.jsonl` ledger holds one record
per repository, tracked ref and failure signature. Named failures use the test ID.
Job failures without a test ID use the job name. Later failures update the same record,
which keeps up to 20 deduplicated `sightings`. A repeat failure on a new run logs
`sighting: <key> run <id>`. The `reruns.json` ledger records rerun reservations and the
newest completed selections so an in-flight rerun cannot revive older completed failures.
The `recurrences.jsonl` ledger records known flake sightings and keeper keys.
Concurrent writers are refused by a file lock (a busy lock is retried for up to 2 s first, so a fork that briefly holds the fd does not flake it). State replacement is atomic.
An active keeper lane is reused on later runs. A regression after that lane
closes gets a deterministic run-suffixed successor; `keeper_key` tracks that
lane while the local head/test row stays unique. A closed lane for the same run
is already handled. Recurrence sightings are deduplicated by run/attempt/action.
A rerun reservation is written before the request to prevent repeat requests
if GitHub's response is lost; inspect GitHub before manually removing one.
For obsolete PR tasks and main tasks after a green run, keeper `not_found`
counts as closed. A permanent cancel refusal is reported once and recorded
with its reason in `cancel-active-dependents.json`. Later runs look up the key
and clear the record when the item closes. A confirmed merge GO can authorize
one new cancellation reason. Transient keeper errors remain eligible for retry.

`deploy/ci-watch/flakes.toml` maps exact pytest/Rust test IDs to keeper items.
Known flakes get one failed-job rerun per run ID; a GitHub attempt greater than
one also counts as already rerun. Further sightings produce fix tasks and
recurrence records. Other failures on a mixed run get tasks immediately.
Unparsed build/job failures get a `<job-failure>` task rather than disappearing.
Nextest `TIMEOUT` lines keep both the binary and test names in the fix task.
The excerpt preserves any stack output near the timeout.

Full nextest jobs append a timing advisory to the job summary. A passing test
appears when its recorded time exceeds 60% of the CI profile's
`slow-timeout.period × terminate-after`. A missing JUnit file or a profile with
test-specific limits produces an availability message. A successful run's
same-attempt advisory also reaches the local overseer findings inbox, with the
run, attempt and test identities. The advisory carries no gate requirement.
Pytest's duration artifact sums setup, call and teardown. Those totals cannot
identify a phase approaching its individual timeout.
Job logs are streamed with a 1 MiB read cap (plus one sentinel byte); excerpts
contain at most 40 lines. Provider tokens, JWTs, private key blocks, secret
assignments, bearer tokens,
credential URLs and sensitive query parameters are scrubbed before persistence
or printing. Raw logs are never stored. Failures beyond the cap may be represented
by a job fallback instead of their test IDs.

For a completed red test run, CI Watch looks for the same-attempt `flake-*`
artifacts when GitHub reports matching base and head repository identities for
the watched repository. The artifact metadata must repeat both repository IDs.
CI Watch checks the archive layout, run, attempt and head SHA, and ties the
upload to the failed suite job’s time window. It verifies each fail-pass
classification against both logs. With
`--keeper`, it creates one priority-10 lesson under
`plangraph:LESSONS-ENFORCE` per suite and test. The definition links the
artifact and names both log files. CI Watch builds the definition locally.
Each scan admits at most ten new lessons and attempts at most ten pending
Keeper deliveries. Excess new sightings use the regular failure path and can
be reconsidered on a later scan. Runs with unproved origin and fail-fail
classifications also use the regular failure path. The workflow stays red.

`flake-sightings.json` holds the first corroborated sighting, the Keeper
delivery status, and verified archive identities for replay. A pending lesson
from before origin validation requires fresh same-repository evidence.
Later run/attempt sightings of that suite and test add one record each to `recurrences.jsonl`,
even when the lesson has since closed.
The Keeper token needs create access under the lessons parent. Dry runs
report corroborated sightings and leave state untouched.

The supplied user service/timer run every five minutes with `--keeper`.
Adjust `WorkingDirectory` and `ExecStart` for the host, then install/enable them
explicitly as user units. This change does not install units. `gh`, the built
Rust CLI, and keeper credentials must be available to the user service.

## Main-freeze handler and batch failures

`plangraph ci-watch --keeper --main-freeze` (the supplied `pg-ci-watch` service runs exactly this; without `--keeper` fix tasks stay local and are not defined or cancelled in the keeper) acts on the runs `plangraph main-state` names as blocking (docs/ci-parallel.md).
When main reads green, it closes outstanding main fixes from both the scan and main-freeze.
The recovery table, one action per ref at a time, with a budget persisted per run in `main-freeze.json`:

| Blocking run | Action |
|---|---|
| failure maps to a FLAKE item (`deploy/ci-watch/flakes.toml`), log complete | one failed-job rerun |
| no FLAKE item, a second red attempt, or a capped log | the fix task of rule 3.46 (once per run) |
| cancelled, timed_out, startup_failure, or an expected job missing | one full rerun |
| an attempt older than the bound T | cancel it, then one rerun |
| budget spent, GitHub refuses the request, run id `none` | no action; an alert for routing |

Each request is reserved in the state file before it is sent and reconciled by reading the run's attempts;
after 10 minutes without a new attempt it stays recorded as unresolved, is never sent again, routing is
alerted and the ref is released. The alerts (`main_red_no_progress`, `main_pending_aged`, `main_state_unknown`,
`main_ref_not_forward_only`, `recovery_*`) go to `alerts.json` in the watcher state directory, each with the party
that is due, for the flow watchdog collector to hand to routing.

A failing head of a pull request that `owners.json` (`prs`, `writers`, `successors`) maps to a batch is not turned
into an unassigned fix lane: the failure is recorded first, delivered with its log through
`CI_WATCH_DELIVER_CMD <writer> <record file>` to the batch's current writer (a successor is followed), kept open
until `plangraph ci-watch --ack=<id>`, and escalated to plan-order after 15 minutes. The watcher never starts a writer.

The handler tracks the full runs of main's current tip by run id, whatever ref they ran on and whether or not the train
pull request is still open. It creates the fix task of rule 3.46 when main reads red and cancels it in the keeper when main
reads green again (a failed cancel stays open and is retried on the next pass).

Main failures attach their fix lanes to the `MAIN-CI-HEALTH` Keeper goal. CI-watch
creates the goal on the first main failure. When main turns green, it records
D-7203 with the cancellation so Keeper can repair the open goal dependency.

For an existing open fix lane still attached to an orchestration phase, use one
Keeper operation batch to attach it to `MAIN-CI-HEALTH` and remove the phase
dependency. Record the migration decision for the affected lanes. Read back each
lane and its two parent edges before applying the batch.
