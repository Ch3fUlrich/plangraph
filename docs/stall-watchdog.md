# Stall watchdog host contract

Both bootstrap scripts install the two-minute scheduler. Linux uses a user timer;
Windows registers a task for the installing user (Python must have plangraph on
its import path). No live scheduler is started by the test suite.
The delivery integration fixtures run the watchdog and remote probe against
disposable state, with the checkout's supervisor reconciliation executable
and fixture-owned notification recipients.

The watchdog reads `PLANGRAPH_SPAWN_STATE` (the spawner default otherwise).
Producers must attach `parent_session` and `item_key` to run records and touch
`session-activity/<session-id>` whenever the parent makes progress. Keeper claim
rows use `session_id`, falling back to `claimed_by`. Missing activity is unknown,
not idle. A running/queued record for the same item suppresses claim alerts.

Configure `PG_URL`, `PG_TOKEN_FILE`, and the spawn state in the scheduler's
environment. Linux additionally reads `~/.config/plangraph/watchdog.env`.

## Review acceptance coverage

`PLANGRAPH_REVIEW_ACCEPTANCE=1` includes the structured review health digest in
watchdog status. The same report can be replayed with `pg-spawnd health report
--fleet --json --since RFC3339 --until RFC3339`. It follows each configured
host's lifecycle cursor and reads exact head-acceptance receipts from Keeper.
Enroll the lifecycle publisher on every host that runs the legacy Python worker.
The Keeper credential must be an all-project router, spawner, or system credential.

A two-hour review interval with activity and no accepted head raises the
`no_head_accepted` alert when every host and the Keeper receipt history cover
that window. Unsupported, unavailable, or partially read sources appear as
incomplete coverage. An exact native two-seat acceptance needs both serving
run records on the accepted head. The fleet silence window resets when that
head passes the writer's final gates. Per-seat statistics use the serving run
evidence from each seat.

## Daily attempt coverage

Set `PLANGRAPH_ATTEMPT_COVERAGE=1` on the watchdog responsible for fleet reporting.
Give it an all-project spawner token and list the other hosts in its
`plangraph/ps-hosts.json` configuration. Each host serves its daily inventory
through the installed `pg-spawnd` executable.

After 00:15 UTC, the watchdog compares the previous day's terminal lifecycle
records and fleet session outcomes with Keeper receipts. An attempt matches
when the run ID, receipt day, and host agree. Fleet daemons without a terminal
timestamp use the first recorded terminal observation. One routing alert per
UTC day lists the counts when any host with observed runs falls below 95 percent.
Reports are stored under `watchdog/attempt-coverage/`. A failed host or Keeper
query is shown as an unavailable comparison in watchdog status, and that day
stays pending until the inputs can be read.

## Watchdog delivery

Events are private JSON files in `watchdog/outbox`. Set
`PLANGRAPH_WATCHDOG_DELIVERY` to a JSON argv array naming the host event bridge.
The bridge receives one JSON event on stdin, re-delivers `completion` events to
the parent, and routes `alert` events to the named recipient. Nonzero exit leaves
the event queued for retry; success acknowledges it. Without a configured bridge,
events remain durably queued: deployment must wire the bridge before claiming
end-to-end nudges. Delivery is at-least-once; consumers must tolerate duplicates.
Acknowledgement does not reset alert state: each condition/recipient has a private
persisted timestamp. `PLANGRAPH_WATCHDOG_REALERT_SECONDS` (default 1800) controls
re-alerting while a condition remains stalled. Invalid session identifiers are
skipped and reported in status rather than aborting other run checks.

`python -m plangraph.spawner.stall_watchdog status` emits the persisted `! stall` lines
for routerctl status to include. Routerctl lives outside this repository; its
host integration must invoke this command or read `watchdog/status.txt`.

A local planned run still waiting for its first dispatch is marked
`stalled_no_leg` after ten minutes. Set `PLANGRAPH_WATCHDOG_NO_LEG_SECONDS` to
change the threshold. The watchdog queues one alert to the parent or to
routing when the parent is unknown. Runs in the admission queue continue to
use the independent queue-expiry rule.

The finished-child rule requires exit age and parent idle age over five minutes,
with no parent activity after completion. The claim rule requires over thirty
minutes idle and no live run. The next two-minute tick detects an eligible stall;
this means an exit can be nearly seven minutes old at detection, not a strict
five-minute wall-clock SLA from exit.
# Stuck OpenCode process trees (D-4220 / D-4221)

The existing two-minute watchdog tick also samples job trees; no additional timer
or installation is required. `watchdog/stuck-samples.json` stores process start
identities, proven ownership, host, summed CPU ticks and the beginning of the idle interval.
The host is `PLANGRAPH_HOST` or the local hostname and is included in findings/status;
samples from another host cannot establish ownership or continue an idle interval.
CPU changes, tree changes, PID reuse and non-loopback TCP connections (including
connecting/closing states) or connected UDP sockets reset that
interval. After 300 seconds a proven running job is cancelled through the normal
spawner cancellation path with reason `stuck_watch_idle_tree`. Log silence alone
does not authorize this cancellation: a buffered seat with an outbound connection
is not idle. The legacy log probe remains diagnostic in the production tick.
The cancellation caller reads the Rust review-cleanup ownership decision
from stdout before deciding whether to cancel the cleanup task.

The motivating dell reviews on 11-06 (run-713f07d9, run-511c0ebc, run-576c669b,
run-9aeb4877) wrote 55–80 byte banners and then waited until the 1500-second review
limit. Process evidence detects this without relying on additional log bytes.

Terminal or missing-record job trees and proven orphan stdio trees use the existing
`reap.kill_proven` path. Ownership requires the job title and recorded start time
or a matching earlier proven same-host watchdog sample when the record is absent.
A present PID/start-mismatched record cannot inherit earlier proof.
Corrupt records, unreadable process/socket
evidence and initial idle samples do not authorize actions. TTY trees, service
trees and unproven processes are report-only. Unclaimed servers are reported
after five minutes; orphan stdio and protected interactive/service shapes are
reported immediately. Alerts use the existing routing outbox and re-alert limits.
Samples persist the last alert and action timestamps: the same condition on the
same process identity is emitted and acted on at most once per
`PLANGRAPH_WATCHDOG_REALERT_SECONDS` (default 1800). A changed condition or process
identity is eligible immediately. Unreadable individual PIDs are skipped; unreadable
or racing file descriptors mark the tree's socket evidence unavailable, report it
without action and reset its idle interval. Failure
to enumerate the process table preserves the previous samples without acting.
Dry-run reports without writing samples or cancelling/reaping anything. Platforms
without Linux process/socket evidence report that limitation in status only,
without routing alerts or signalling.
Check failures are isolated from completion and claim processing.

`read_runs` only reads snapshots; `sweep_runs` owns queued-run expiry and corrupt-record diagnostics during a watchdog tick.
The backlog regression runs a watchdog tick with the Cargo-built attempt projector
on an isolated PATH. It checks that the fresh run is delivered first in the 25-attempt
batch and that its delivery marker is saved.

Docker and containerd processes identified by runtime ancestry or Docker
cgroups are recorded as container-owned in the process samples. They are
excluded from unclaimed OpenCode alerts.

The per-run stuck deadline resets on a change in tree CPU, Linux descendant
identity, or stdout activity. Windows samples the Job Object's total CPU
with child membership unobserved.

Current role caps and `tool_loop`/`stuck` monitoring are documented in [SPAWNER.md](SPAWNER.md). Host probes use the same role and measured card-class stall limits as run monitors.

Silent-run findings retain the bridge-compatible `completion` kind and distinct event IDs for new stall episodes and cancellation escalations.
Their durable `watchdog/alerts/*.json` records use `kind=stall` and retain
`stalled_at` (episode start plus the stall limit) and `noticed_at` (detection time).
Repeated ticks preserve the same alert until a new episode or cancellation escalation.
Completed runs without an item still deliver to the parent Inbox; their
`keeper.delivered` marker records `not-applicable: no item` because the item-event
API has no target. This holds whether keeper transport is configured or absent.

The scheduled Windows watchdog runs the stall tick. The Windows work-copy
reaper requires readable working directories for processes in its session.
When that evidence is incomplete, it retains the checkout and records the reason.

### Orphaned shell keepalives on Windows

The x64 Windows task also runs `plangraph orphan-keepalives --apply` after its stall tick.
`plangraph windows-watchdog-install CHECKOUT PYTHON` reads the checkout template,
registers the UTF-16 task, and pins the installer executable or the path in
`PLANGRAPH_BIN`. Pass `DESTINATION disabled` to write the task XML in a specific directory
and leave the task disabled. The Windows bootstrap uses the watchdog CLI and
builds the installer from the checkout if needed. A bare `PLANGRAPH_BIN`
command resolves on PATH. A failed task registration reports both diagnostic
streams.
`windows-watchdog-render CHECKOUT PYTHON OUTPUT` writes the XML for inspection.
The renderer escapes supplied paths for XML. The two actions share a
two-minute execution limit. The command checks for exact `tail -f /dev/null`
and `sleep infinity` invocations at least 12 hours old whose parent is gone and
whose CPU time stays flat during the sample. A process with unavailable ownership
information or a protected checkout is ineligible. The check uses the same process
handle for sampling and termination.

Run `plangraph orphan-keepalives` for a report-only sample. In the Plangraph state
directory, `watchdog/orphan-keepalives.json` reports the stale count, working-set
bytes observed before termination, and each PID, age, command and stop outcome.
`watchdog/orphan-keepalives.ndjson` records stop requests and their outcomes.
Use its timestamped `sample` records to check the seven-day observation window.
Each completed apply-mode check records the stale count and working-set bytes
observed before any stops, plus the number of successful stop requests.
Zero-count samples are retained. Report-only checks update the latest JSON
without adding an observation to the journal.
