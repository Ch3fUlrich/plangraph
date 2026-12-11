# Flow watchdog (D-5050)

Build `cargo build --manifest-path rust/Cargo.toml -p pg-worker-core --bin
flow-watchdog --release`; install the binary in `~/.local/bin`. Copy the service
and timer from `deploy/watchdog` into the systemd user unit directory. Configure
`~/.config/plangraph/flow-watchdog.env`, then enable the user timer. Installation
and live activation are intentionally not performed by tests.

The checker consumes a required JSON snapshot, not an LLM. A host collector must
atomically refresh `~/.local/state/plangraph/flow-snapshot.json` before each tick:
`pace`, `budget` are weighted daily Claude pace and budget from
`tools/claude_usage.py pace`; `ci_failed`, `ci_total`, `infra_failed` count the
same CI window (infra failures are a subset of failures); `review_age_hours` is
the maximum age of an in_review item; `review_rounds` is the maximum per PR;
`critical_idle_hours` is the #690 critical-path idle measurement; `coding_vm_runs`
and `worker_idle` describe placement; `host_drift` compares expected host code refs;
`closes_recent` and `closes_previous` count equal-length daily windows.
The fields above are required; budget must be positive. Missing data queues a durable invalid-snapshot alert.
The seven condition groups produce 8 rule names: placement and host drift are separate.

Collectors with review-route and served-leg telemetry can supply `review_leg_activity`.
Use the route's first ruled leg for `first_leg`, put the actual served review counts
in `served` keyed by leg, and set `window_seconds` to the length of the complete
observation window. A window of at least 3600 seconds with at least one served
review and no reviews served by the first leg queues one `review-leg-unserved`
alert. The active identity is the leg, so refreshes with new counts in the same
outage do not repeat the alert.

`writer_activity` takes a Unix-seconds `now` and a `writers` list from the fleet
session collector. Each writer supplies `host`, `session_id`, `parent`, `busy`,
`idle_since`, `head`, `last_commit`, and the launch record's `status_path`.
The collector includes the newest `review` with `head` and `verdict` and the
observed `status` with `path` and `last_line`, or null for missing evidence.
At 20 minutes of idleness, `writer-idle` reports REQUEST_CHANGES, an unreviewed
head, or a missing READY, BLOCKED, DONE, or `<NAME> DONE` line in the expected file. The alert
uses the parent session as its recipient and queues once per idle interval.

The Linux service sets `PLANGRAPH_WATCHDOG_PROC_ROOT=/proc`. Each tick reports
live shells older than two hours whose current directory has been unlinked.
`deleted-cwd-shell` includes the PID, shell name, and process age. The process
start time keeps the alert stable across ticks and distinguishes PID reuse.
The watchdog also counts old Codex sandbox wrappers, Cargo, and pytest
processes in unlinked directories. It reports the count per host as
`deleted-cwd-review-processes`. Bound commands inside review checkouts with
`timeout -k 10s` so a process that ignores termination gets a kill signal.

Collectors may also supply `hosts` (an omitted list defaults to empty for compatibility).
Each entry requires `host`, `checkout_head`, `origin_main_head`, `behind_commits`, and
`age_hours`, and its disks in one of two forms.

- Keyed `disks`: an array of `{device, used_percent, consumers}`. `device` names the filesystem
  (on Unix the decimal `st_dev` of the sampled path, on Windows a volume id the collector picks),
  `consumers` is an optional array of `{path, bytes}` measured on that filesystem. Samples with
  the same `device` are one filesystem. When `disks` is present it is the whole disk observation
  of the row: the legacy fields beside it are ignored, and a device that is not listed is unknown,
  not recovered.
- Legacy: `tmp_used_percent` and `root_used_percent` (both required) and an optional
  `work_used_percent` array of anonymous percentages.

A filesystem crossing is used strictly above 85%; exactly 85% is recovery. On the local host a
legacy root percentage belongs to the filesystem of `/`, and a legacy temp percentage to the
filesystem of `PLANGRAPH_HOST_TMP_PATH` when that names the path the collector samples; every other
legacy percentage names no filesystem. Hosts are keyed by the canonical id of the host registry
(`$XDG_CONFIG_HOME/plangraph/hosts.json`), so a row labelled with an alias is the same host. The
local host is `PLANGRAPH_HOST_NAME`, else the registry's `self` entry.

`host-disk` alerts once per crossing. The key of a crossing names the host and its filesystem
(`host-disk: host="H" fs="D"`); samples that name no filesystem share one aggregate key
(`host-disk: host="H"`) and a bare alert. A crossing that has consumers queues one measured alert
(`... measured top=PATH=BYTES ...`, the five largest) once, optionally after a bare alert; the
measured key then stays for the whole crossing, so moving sizes or a missing measurement queue
nothing more. For the local host the watchdog fills the consumers of a hot filesystem the
collector gave none for from `disk-watermarks.json` in the spawn state directory
(`PLANGRAPH_DISK_WATERMARKS` overrides the path), keyed by device, and only from a row measured
after the last recovery of that filesystem that the watchdog observed (`disk-recovered.json` in
its state directory); a row without a time is accepted only while no recovery has been observed.
The watermark file is Unix only: on Windows the local alert stays bare unless the collector
supplies keyed consumers.

Recovery needs a sample of the same filesystem at or below 85%. A host missing from a snapshot
keeps all its `host-disk` and `host-code` keys, and a filesystem missing from its host's keyed
list keeps its key. An aggregate key names no filesystem, so it is never assigned to one: it ends
only when the host's row is complete (a keyed `disks` list, or a legacy row that lists
`work_used_percent`, even as `[]`) and has no hot sample, and the keyed crossings of the same row
queue their own alerts meanwhile. A legacy row that omits `work_used_percent` did not observe the
work mounts and does not end an aggregate. Each queued disk event carries a unique `transition` id (a counter in `disk-transition-seq`), by which its pending copy is acknowledged. The
watchdog commits the key of a queued disk event to `active` before it evaluates a snapshot or
drains the queue, so a crash between the two writes never queues the event twice; an observed
recovery retires the queued events of that crossing and the next crossing gets a new id.
`host-code` alerts when the spawner checkout
is behind origin/main by more than 10 commits **or** 24 hours. The collector must
provide the ancestry-based behind count and age in hours since the first missing
origin/main commit, not the checkout commit's timestamp. Equal heads or a zero
behind count do not alert merely because the checkout is old. These two additional
conditions emit stable per-host identities with JSON-escaped identifiers; no Git or host access
is performed by the checker. Collectors must refresh origin/main before measuring.

## Busy sessions with quiet transcripts (D-5225)

The optional injectable `session_activity` snapshot reader adds one `busy-quiet`
condition. Omit the block only for collectors that do not implement this reader;
an explicit null/error is unknown, not healthy. Its input is:

```json
{"session_activity":{"now":10000,
  "sessions":[{"session_id":"session-1","role":"build","busy":true,
               "transcript_mtime":8740}],
  "runs":[{"run_id":"run-1","parent_session":"session-1","ended":9000}]}}
```

Implemented collectors must always emit `session_activity` on every snapshot,
using `null` for a failed or partial read of the whole block rather than omitting
it. Absence is reserved for legacy collectors without this reader; compatibility
means the checker cannot distinguish a contract-violating omission from legacy
non-implementation. Within a present block, retain failed evidence explicitly.

Collectors implementing this reader must also declare the top-level boolean
`session_activity_supported: true` on every snapshot. With that capability marker,
an omitted `session_activity` reports `busy-quiet unknown=reader`; an explicit
null does the same. The marker is optional for legacy snapshots, and an omitted
or false marker never suppresses a present block. This capability declaration
removes the omission ambiguity above for collectors advertising support.

`now`, transcript mtime and run `ended` use Unix seconds (fractions allowed).
The injected collector supplies the complete session list and spawner run records,
including each run's parent session and end time. `ended: null` means still live;
`runs: []` proves no runs, rather than failed enumeration. Busy sessions alert
strictly after 1200 seconds of transcript silence only when every run for that
session has ended. Unrelated live runs do not suppress the condition. No runs at
all also qualifies. The last ended run is the one with the greatest end time
(run ID breaks ties), or `none` when there are no runs. Idle sessions do not alert.

Ties select the lexicographically greatest run ID, independent of input order.
Rows with a literal `busy: false` are skipped before validating session ID, role
or transcript evidence. Missing or non-boolean `busy` cannot establish idleness
and reports `unknown=sessions`; busy rows still require a nonempty ID and role.

Rows are grouped by nonempty session ID before evaluating alerts. Identical rows
collapse to one; conflicting rows produce one `busy-quiet session="..." unknown=sessions`
identity, independent of row order, rather than retaining multiple quiet periods.
Groups whose rows are all explicitly idle remain skipped without validating details.

Malformed rows with a readable session ID intentionally use `busy-quiet session="..." unknown=sessions` for both message and active identity instead of `busy-quiet unknown=sessions`. On upgrade, a standing unknown may re-key and alert once per affected session; downstream matchers must accept the session-qualified form.

Each firing session queues one routing line, with JSON-escaped identifiers:
`FLOW-WATCHDOG: busy-quiet session="session-1" role="build" quiet_age_seconds=1260 last_ended_run="run-1"`.
`quiet_age_seconds` rounds fractional silence up to the next whole second, so
every firing line displays an age greater than the strict 1200-second threshold.
The existing durable active/queue mechanism keys this condition by session ID and
transcript mtime, not the increasing age or other display details. Repeated ticks
in the same quiet period without observed recovery do not re-alert; transcript progress starts a new period,
and an observed recovery clears the active identity just like existing rules.

Live-own-run suppression counts as an observed recovery and ends the standing
identity even when the session remains busy and transcript mtime is unchanged.
When that run ends, the unchanged quiet period may queue another alert. A live
run before the first firing never creates a durable skip identity: ending it
allows the first alert. Ordinary repeated ticks without recovery remain deduped.

Condition-local unknown evidence takes precedence over live-own-run suppression:
a live run does not hide unreadable transcript or run evidence. Its unknown line
remains deduplicated until the evidence recovers; with readable evidence, a live
own run suppresses the quiet alert and clears the standing identity as above.

Collectors must retain failed reads: null, missing or malformed transcript mtime
and run evidence produce the condition's own `busy-quiet ... unknown=transcript`,
`unknown=runs`, or `unknown=transcript,runs` line for each affected busy session, never a
healthy result or the unrelated `invalid snapshot` rule. A malformed run record
with a readable, nonempty `parent_session` invalidates run evidence only for that
parent, including a missing/invalid ended-run ID or a bad/future end timestamp; other
sessions retain their own run evidence. A record with an unreadable parent, or
a missing/null/malformed run list, invalidates run evidence for every session.
Missing/null/bad
session lists, clock or reader blocks similarly report condition-local unknowns.
Unreadable run evidence queues a block-level `busy-quiet unknown=runs` line only
when no per-session line reports unknown run evidence, including an empty session
list or only idle sessions. This fallback retains failed reads without pairing
the same run failure with a redundant block-level line. Reader, clock and session-list validation failures return their
own unknown first, without evaluating later evidence blocks.
Unknown run lines caused by malformed records include `run_record_index=N`, the
zero-based offending record position (the first for that parent or block).
This diagnostic is display-only and does not change the standing unknown identity
when records move; unreadable whole lists have no record index to report.
Condition-local evaluation requires the outer snapshot to deserialize and pass
its existing validation. If unrelated required fields or host records are invalid,
the durable `invalid snapshot` alert supersedes all condition-local unknowns;
`session_activity` is not partially evaluated in that case.
Specifically, required-field and host-record deserialization errors, inconsistent
CI counts and a nonpositive budget return `Err` from the validation closure in
`flow-watchdog.rs`; only its `Ok` arm calls the quiet reader. The legacy findings,
host messages and stuck-condition messages in that arm are condition alerts,
not validation errors encoded as messages.
An invalid outer snapshot is not an observed quiet-session recovery: the checker
retains existing `busy-quiet` active identities without evaluating new evidence.
Thus a valid, invalid, valid sequence queues one quiet alert for an unchanged
period, plus the independent invalid-snapshot alert; a later valid recovery still
clears the quiet identity normally. Legacy condition identities are unchanged.
Timestamps must be nonnegative and no later than `now`. No transcript contents,
live session services, spawner files or LLMs are read by the checker itself; the
snapshot remains the injectable read boundary. This detects busy sessions waiting
on non-iterating shell loops as well as waits on already-ended children, without
adding a timer, cancelling work or making any live deployment change.

## Delivery

Routing uses the existing `PLANGRAPH_WATCHDOG_DELIVERY` JSON argv bridge contract
(see stall-watchdog.md): one JSON alert on stdin with recipient `routing` by default and one
message line per condition/session (the original eight rules share one line).
`PLANGRAPH_FLOW_PUSH` is an explicit
JSON argv push hook receiving the same event. No existing push implementation or
#690 implementation was found in this checkout; measurement reuse is an input
contract, not a claim of live integration. Both hooks must be wired by deployment.
Without a hook, events wait in a durable queue. Successful channels are
checkpointed independently. Each standing active identity is suppressed until
recovery or a new identity; delivery is at-least-once across a crash during acknowledgement.
Systemd prevents concurrent ticks of this service; do not run manual concurrent
instances against its state directory. Routing advances despite pending push;
the queue retains its head and newest 255 events, reporting overflow on stderr.

## Collectors, freshness and host integration

Collectors, freshness and host integration are deployment prerequisites, not supplied by this checker.

`plangraph flow-snapshot --json` reads one observation pass and writes the watchdog input.
Use `--out PATH` to override the default `flow-snapshot.json` under
`PLANGRAPH_STATE_DIR`, `$XDG_STATE_HOME/plangraph` or
`~/.local/state/plangraph`. `--json` prints the published payload to stdout.
The collector syncs a same-directory temporary file and replaces the destination atomically.
A required input failure exits 3 and keeps the last valid output. Invocation or publication
errors exit 2. Stderr records the outcome and names missing inputs. On a successful partial
observation, `unavailable_inputs` in the JSON names the optional readers whose watchdog
fields are omitted.

- Keeper supplies the JSON snapshot and agent-ready list. The collector checks current
  item details against the snapshot's state and epoch before reading its review round or
  activity. A ready-query failure leaves close counts, review and lease facts, and
  `pending_by_role` available. `ready_families` groups ready projects by Keeper owner.
  Set `PLANGRAPH_FLOW_CRITICAL_TARGET` to the critical-path stall service's target.
- Set `PLANGRAPH_ROOT` to the repository checkout, or run from within it. The collector
  reads its GitHub `origin` and checks forward-only main before counting completed main
  push runs for the test workflow whose exact heads are on that ancestry, over one
  seven-day window. The local Git object store must already contain the observed main
  tip and run heads. The collector leaves Git refs alone. Unit SHAs compare direct-copy
  units assigned to the local role in the deploy manifest against installed files.
  The existing `tools/claude_usage.py pace --json` supplies Claude usage.
- Configure comma-separated `PLANGRAPH_FLOW_CODING_HOSTS` and
  `PLANGRAPH_FLOW_WORKER_HOSTS` using the sampler's host IDs. The collector reads
  each host's latest row from `PLANGRAPH_FLEET_SERIES_DIR`, defaulting to the collector
  state directory's `fleet` subdirectory. A future, unreachable or more than five-minute-old
  row cannot establish placement. The local checkout observation uses
  `PLANGRAPH_HOST_NAME`, `PLANGRAPH_HOST` or the host registry.
- Optional `PLANGRAPH_FLOW_LEGS` selects comma-separated leg keys for recent scoped
  observations from the existing leg-state store. `PLANGRAPH_FLOW_LEG_STATE_DB` overrides
  its path. The observations include time, status, account and combo.
- Optional `PLANGRAPH_FLOW_HOST_IDLE_FILE` names a separately published JSON object with
  `observed_at` in Unix seconds and `snapshot` in the host-idle schema below. The
  collector validates that schema through the watchdog's resource evaluator and checks
  the same five-minute freshness bound. The minute sampler supplies the placement
  counts and the separate typed observation supplies resource caps, slots, RSS and
  free bytes.

The collector reports verified operator-order evidence as unavailable and omits
`ordered_items`. Other conditional watchdog fields also require their own typed evidence.
Use `--readings FILE` to inject one JSON observation for tests without contacting sources.
The collector and watchdog run separately. Unit scheduling and activation are deployment work.

## Optional turn-budget reader

Set `PLANGRAPH_TURN_BUDGET_STATE_DIR` to the fleet state root to opt into the
small read-only Rust status reader. Unset, the watchdog never reads session
counts. The reader scans `<state>/status/*.json`, skips corrupt/unrelated files,
and recomputes each rolling-hour count at the tick's time. See
[Turn-budget hook](turn-budget-hook.md) for the producer and schema.
Over-budget sessions each enqueue one exact `TURN-BUDGET <role> <session>
wake=<n>/<cap> hour=<n>/<cap>` message, without a `FLOW-WATCHDOG:` prefix;
both caps firing still yields one line. The active-set/queue machinery keys these
alerts by `(role, session)`: changed counts refresh the active, queued and pending
line in place, retaining delivery checkpoints rather than enqueuing each tick.
After delivery, count changes stay suppressed until recovery; a subsequent breach
can alert again. `PLANGRAPH_TURN_BUDGET_NOW` optionally supplies Unix seconds for
deterministic reader tests; leave it unset for normal system-clock expiry.
No collector,
settings change, hook installation or live activation is performed by this lane.
Budget refresh compacts legacy duplicates by identity, preserving the oldest
event's channel acknowledgements. Corrupt or unreadable pending JSON is preserved
and skipped for refresh/delivery rather than aborting independent queued routing
or suppressing unrelated alerts. The shell-delivery integration suite is Unix-only;
its opt-out subprocess clears both budget-reader variables, including the clock.
Pending reads are capped at 1 MiB plus one overflow-detection byte; oversized
files follow the same preserve-and-skip path without an unbounded allocation.
Portable unit coverage checks the exact cap and overflow; delivery coverage also
pins preservation while unrelated queued routing continues.

## Host idle capacity (HOST-IDLE-CAPACITY-ALARM, first slice)

The optional `host_idle_capacity` block consumes the same JSON object as
`host-idle-capacity SNAPSHOT.json`. The standalone command prints one sorted,
deduplicated `IDLE <host> slots=<n> ready=<m>` line per eligible host. The watchdog
queues these messages immediately through its existing routing/push delivery.
Alarm identity is per host, so count changes print current observations without
repeated pings until an observed recovery.
The collector also supplies the resource observation time in
`host_idle_observed_at`. With that timestamp, the watchdog tracks a
`writer-host-idle` episode when a host can admit work, has ready items, and
has zero bound writer slots. It alerts once after more than 15 minutes of
observed idleness. Missing readings, gaps over ten minutes, a writer start,
or loss of ready work or capacity break the interval.
Omission preserves legacy snapshots; malformed present input fails snapshot
validation rather than reporting healthy capacity.

```json
{"hosts":[{"host":"fixture-host",
  "caps":{"max_runs":8,"max_writers":4,"max_seats":4,"max_sessions":2,"mem_floor_mb":3000},
  "table":{"version":1,"active":[],"queued":[]},"rss_mb":{},
  "mem_available_mb":26000,"writer_mb":2048,
  "disk_free_bytes":20000000000,"cpus":32,"load1":3.0}],
 "ready_items":[{"key":"demo:A","ready":true,"blocked":false,"claimed":false}]}
```

Collectors supply complete current slot tables, per-slot RSS in MiB, available
RAM in MiB, the minimum disk free bytes across admission filesystems, CPU count
and one-minute load. Missing RSS reserves the entire slot promise. Writer slots
are bounded by writer/run caps and RAM above the configured floor after honoring
unmaterialized reservations. The existing disk alarm floor must be met; a host
with load at or above its CPU count emits nothing. Zero writer reservation,
invalid identifiers, table versions and load samples are rejected. The ready
count includes distinct keeper keys only when ready, unblocked and unclaimed.
This is an observation of physical resource capacity; it neither grants a slot
nor bypasses the admission queue. Callers must still perform normal admission.

This slice performs no network or live keeper reads. The host and keeper
collectors must supply a coherent, fresh snapshot on each invocation; the checker
has no freshness inference. Live collection and the resume-digest, orchestrator
heartbeat and scheduler integrations remain open; these entry points are absent
from this checkout. They should consume this check rather than reimplement it.
