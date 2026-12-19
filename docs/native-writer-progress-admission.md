# Native writer progress admission (ROUND-CAP-AUTO-REPLAN, D-5964)

`pg-spawnd` tracks identified implement runs in its shared state directory. It
uses `card.batch_key` as the ledger key when supplied and the item key otherwise.
The item comes from `card.item_key`, `card.item`, or `PLANGRAPH_SPAWN_ITEM`,
with the first typed batch member as a fallback. Keep the same batch key across
fixes for different members. The batch ledger governs admission, and each
review verdict belongs to the member that was reviewed. This gate covers
native-spawner implement runs with an item identity.

The first batch launch defaults to `round_cause: initial` and holds the ledger
while it runs. Numbered fixes start at 1 and share one sequence across causes.
Subsequent cards default to `review_finding`. The other fix causes, `red_ci`,
`rebase_main`, and `fast_check`, require a nonnegative integer `failing_checks`.
For each prior fix, the progress count adds confirmed HIGH and MED findings
to the failing-check count from the following fix card. Admission uses the
incoming card for the latest fix, falling back to the prior fix's recorded
count and then the last observed count when evidence is omitted.
Numbered records persist their cause, check count, and replan level alongside
the round number, PR, verdict path, and progress counts.

## Review verdicts

Give review-driven fixes an absolute `round_verdict_file` output path and use
a stable `pr` URL when available. After reviewing a fix, write the verdict for its
returned writer run ID and recorded item. Here is an example.

```json
{
  "writer_run_id": "run-0123456789abcdef",
  "item_key": "plangraph:EXAMPLE",
  "pr": "https://forge.example/project/pull/1",
  "verdict": "REQUEST_CHANGES",
  "findings": [
    {"severity": "MED", "confirmed": true, "clear_fix": true,
     "text": "The complete confirmed finding, verbatim."}
  ]
}
```

Use `pr: null` for a fix without a PR. A batch can attach a PR after earlier
PR-less rounds. Each verdict must match its run, member, and recorded PR.
The orchestrator confirms findings, and admission counts only confirmed HIGH
and MED entries. The snapshot keeps LOW and unconfirmed findings verbatim as
well. Each finding needs nonempty text and a boolean `confirmed`. Use
`clear_fix: true` to mark a clear fix. An `ACCEPT` verdict requires zero
confirmed blockers and stops further review-driven fixes.

Native batch fixes require one class-search row in the writer status file for
each HIGH or MED finding. The prompt groups the findings by file and keeps
their original review numbers, starting at one. Use
`CLASS HEAD/N | class | searched: files and symbols | none` or replace
`none` with the number of sibling fixes followed by `more fixed`. The fix
receipt stays incomplete if any row is missing, duplicate, or malformed.

Before the next writer starts, admission reads prior verdict files and saves
immutable `runs/<writer-run-id>/round-verdict.json` snapshots. Missing required
verdicts and invalid, oversized, or mismatched verdicts refuse admission.
Check-driven fixes may omit the verdict path and contribute zero review
blockers in that case.

## Admission and replanning

### Native batch ownership

Rust submissions check the originating state's run records before placement,
including its forwarded receipts. The explicit CLI batch preflight checks the
configured spawn state. Target admission checks the owning host's records
before launch. Its local lane guard reports `lane_collision` with the held item
key and owning lane, including for queued writers. The batch scope check
also covers stored push refs and item keys on live, queued and starting
native records and reports `duplicate_batch: RUN_ID`. Rust
submissions from the same state serialize overlapping scopes through the
launch acknowledgement. An orchestration-only host defaults to zero writer
places. It needs a positive host-wide limit to serve as a fallback after workers.

The native supervisor holds a lock for the canonical checkout through the
pipeline. A second run on the same checkout receives `writer_clone_busy`
even when its run record has a different ID. A cooperative stop reports
`stopping` while the supervisor or a recorded survivor is still live.

On Linux, the native supervisor publishes its PID and start token before
checking the workspace. A launch already marked cancelled stays cancelled.
The CLI's dedicated bootstrap supplies its identity until the native supervisor
starts. Cancellation uses the owning host's record and process-tree verification.
Use `plangraph_agent_cancel` with the exact `run_id` to stop an individual writer.
The returned run record distinguishes `stopping` from `stopped` or `cancelled`.

A lock per ledger covers admission through run-record creation. Overlapping
admission refuses with `round_admission_busy`, and an unfinished writer on the
ledger refuses with `round_in_flight`. Keep the ledger in one spawner state
directory. Admission counts numbered implement rounds and skips prompt-only
directories, dry runs, refusals, and voided attempts. Malformed existing
records refuse admission.

The stop rule lives in `rust/pg-spawnd/src/round_progress.rs`. A count must be
strictly below the earlier best to reset the miss streak. Round 1 counts as
a miss. Three consecutive misses trigger `no_progress`. From round 3 at the
initial level, a count above half the round-1 count triggers `slow_progress`.
Round 9 always refuses with `round_cap`. At a stall, `card.narrow_fix: true`
permits a single final fix within the cap when the latest verdict has 1–2
confirmed MED findings, all marked `clear_fix: true`, and zero confirmed HIGH
findings.

Reviews use the primary `file:line` citation of each HIGH finding to detect
churn. A pair of adjacent reviews churns when they cite a shared file. Two
consecutive churn pairs stop the lane with `high_file_churn`. For a published
lane the terminal replan receives the three review rounds and defines the
slices before closing the original PR. An unpublished lane uses the existing
claim return and reports its findings to routing.

For a batch with a PR, a stall queues a replan under `replans/` by batch, PR,
and next level. The job uses the Keeper item for item details and the batch
ledger for review findings. It plans slices and reports them while keeping the
PR open. Admission refuses with `round_replan_pending` until the saved job has
a plan and an acknowledged report, even if a retry reports fewer failing
checks. The next admitted fix records the new level and starts both its miss
streak and HIGH file comparison there. Refusals leave a run record. Dry runs skip enqueueing.

Terminal PR replans are queued by the same batch ledger and PR, so one batch
has one terminal job per PR; the job keeps the triggering member as the Keeper
item for item text. They define slices under that parent item and close the PR
unmerged. Each slice records explicit files in Keeper. The feeder reads the
launch write set from the slice's spec card and skips slices without one.
The replan job runs
the strongest available planning leg in a disposable worktree and supplies
the item text, counted files, confirmed findings and recorded failing-check
counts. The planner groups files by failing area and puts shared test selection,
execution or setup changes in their own slices. The job rejects a plan with
missing or duplicated files or a shared test path mixed into another
slice. Lockfiles and generated files are excluded. An invalid response leaves
the job pending. A planner still running or queued at the wait limit is
cancelled before the next attempt. Saved steps let retries skip completed work.
The report uses one delivery ID per job and reaches `sent` only after a
receiver receipt of the form `sent <id> seq=<n>`.

## Returns without a PR

A stop without a PR queues a return. Before reporting, the return binds to
`claim_epochs` from the original terminal initial run in the same ledger.
It uses a saved origin run ID when present, or a single eligible run that
ended by the queue time. A run with surviving processes still holds its lane
and cannot supply a return receipt. Missing or ambiguous receipts leave the
job pending. The settlement port passes the recorded epoch to Keeper's release
command and uses its existing authorization. A confirmed newer epoch or
an item already returned to open settles the original receipt. Other errors leave the return
pending.

Reports preserve the full text in the job and bound the delivery line by both
its character count and ASCII-escaped JSON byte size, leaving room under the
4,096-byte wire cap. A legacy saved line is retried as recorded. A definitive
size refusal lets the runner shorten it under the same delivery ID.

## Voided attempts

The spawner marks a failed attempt `round_void: true` when it never obtained a
PID or a bounded Git fingerprint proves HEAD, tracked diff, and untracked file
contents stayed unchanged. Voided attempts consume neither rounds nor progress
counts. Successful runs and failures with changed files remain in the ledger.
The spawner keeps Git config guard failures and treats missing fingerprints
conservatively. Use one writer per checkout so unrelated edits cannot obscure
the fingerprint.

Progress tests use isolated Rust Git fixtures so inherited hook repository
variables cannot redirect fixture commits into the pushing checkout.

A native Codex writer with an item identity takes the host admission lock
before its first turn. Its run record stores numbered `native_fix_rounds`
with the head, failure cause, blocker count and redacted failure output.
Admission reads them alongside standalone rounds. Failed checks and review
findings share the eight-round ceiling across sessions. A stall queues the
existing PR replan or PR-less return job.

Native submit and fleet writers use the same host run and Keeper lane checks.
The Claude launcher holds the spawner state lock through run-record publication
on the execution host. `--dry-run` checks ownership without taking a reservation.
On WSL, the local launcher resolves the isolated uv environment before reserving
the run. An invalid environment aborts before a starting record is written.
The watchdog recovers the saved ownership when respawning a session.
Keeper-backed lane admission reads `show.work_exists.lanes` for each admitted key. A
Keeper lane held outside this checkout is a collision. The launch repository's
checked-out branch is ignored in that read. When `PG_URL` is set, an unavailable
or malformed answer refuses with `keeper_lanes_unknown`. An explicit
`lane_override_reason` on a native card, `lane_override` on typed fleet input,
or fleet `--lane-override REASON` can override a Keeper refusal. Each requires
a nonblank single-line reason. Native
admission writes an applied reason to the run record as `lane_override`. Fleet
admission keeps the supplied reason with the admitted launch metadata.
With `PG_URL` unset, admission reports local-only mode and checks local run records.
Local admission and round-progress fixtures use an explicit local-only policy.
The lane-admission CLI fixtures cover configured Keeper responses separately.
