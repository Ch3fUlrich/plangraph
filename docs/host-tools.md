# Rust host tools: disk hygiene

`host-sync --check-protoc` compiles a probe that imports
`google/protobuf/field_mask.proto` and prints its include status. It uses
`PROTOC` and `PROTOC_INCLUDE` when configured.

`host-sync --install-wsl-guard POLICY HOST` installs the WSL guard system units
and writes the configured floor for hosts with Windows memory placement.
See [the WSL rollout notes](operations/worker-disks.md#wsl-cache-guard).

NOTE Host-sync sessions. Add `host-sync --check-protoc` to the host setup check
and record its output on all three workers. On the affected worker, install the
well-known include files that match its system protoc and repeat the check.
Temporal builds use the SDK's vendored descriptor compiler. Verify the worker
build during the Dell push-gate probe with its normal shared Cargo target.

Build `pg-disk-hygiene` with `cd rust && cargo build -p pg-worker-core --bin
pg-disk-hygiene --bin pg-process-cwds --release`, using the environment's shared `CARGO_TARGET_DIR`.

`pg-disk-hygiene --repo PATH --root WORKTREES --pins PINS.json --dry-run`
reports an alarm at 75% used or below 5 GiB available. At 80% used or below
10 GB available, `--apply`
reclaims ignored `target/`, `rust/target/`, `node_modules/`, and nested
`__pycache__/` / `.pytest_cache/` in registered clean worktrees
idle over 24 hours. The timer can also remove clean linked worktrees from
terminal native runs. Git probe failures keep the affected checkout. Freed
bytes include caches and eligible worktrees actually removed.
The main checkout, locked trees, pinned paths, `plangraph-md-sync`, keeper
`live-*` paths, active runs and process working directories are protected.
The mandatory pins file is a JSON array of absolute paths exported by md-sync;
missing or malformed protection data fails closed. Unknown run state fails closed.

An apply pass also resets failed transient user units with generated run-scope or
watcher-service names after they have stayed failed for over a day. It verifies
the unit identity and transient property before resetting it. The report lists
confirmed resets and any reason the cleanup stopped.

The shared cache roots are `PLANGRAPH_CARGO_TARGET_DIR` (default
`$HOME/.cache/plangraph/cargo-target`, with home expansion and absolute-path
resolution) and `$HOME/.cache/pg-target-po`. They can be reclaimed only with no
build process running and a nonblocking exclusive lease on the sibling
`<target>.plangraph-lock` file. Spawner runs hold shared leases on that same
file; cleanup skips a leased root and holds its exclusive lease through scanning
and deletion. The lock file stays in place after release.

On approved x86-64 Linux and WSL hosts, install the pinned compiler cache with
`plangraph setup apply --component sccache`. The installer checks both the
release archive and the executable before replacing `~/.local/bin/sccache`.
Inspect the installed binary with `plangraph setup check --component sccache`.

Spawner builds, pre-push preflight, Git hook installation and CI use
`~/.cache/plangraph/sccache` for compiled objects. Set
`PLANGRAPH_SCCACHE_CACHE_SIZE` in the host's build environment to change the
default `20G` cap. Start a fresh sccache server after changing the cap.
Self-hosted CI uses the host's installed binary through the shared Rust setup
action. Each runner without sccache uses the same missing-wrapper fallback.
`SCCACHE_BASEDIRS` can list the absolute roots of equivalent checkouts before
server startup to normalize paths in cache keys.
`sccache --show-stats` shows hits, misses and cache usage. With sccache absent,
the build environment warns once and Cargo continues without a wrapper.

The shared target cap defaults to 32 GiB per root. A valid
`PLANGRAPH_CARGO_TARGET_CAP_GB` value takes precedence over the host file
`cargo-target-cap-gb` in `$XDG_CONFIG_HOME/plangraph` (default
`~/.config/plangraph`). Both take a nonnegative GiB value. Post-run trimming
removes the oldest idle incremental sessions and stale
`build/<crate>-<hash>` variants, keeping the newest compile unit and run unit per crate and profile.
Candidates must be idle over one hour; recent, unknown and sole variants survive.
`pg-disk-hygiene --repo` also checks the main checkout's own `rust/target` once
idle for an hour, identified by Cargo's `CACHEDIR.TAG` or `.rustc_info.json`.
The cap triggers reclamation. Protected artifacts may keep usage above it.
When the configured target moves, hygiene also checks the original
`~/.cache/plangraph/cargo-target` and its pool with the same per-slot leases.
The timer checks each candidate's owning path against process references and
rechecks protection under its lease immediately before removal. A live build
protects its own target while unrelated idle candidates can be reclaimed.
Discovery checks marked `preflight-cargo-*` targets beside the configured
shared target and marked `pg-affected-*` directories under scratch. Selector
scratch uses the run's in-directory `.lease`. An active Cargo allocation can
appear in the keep report even when it sits beyond the shallow cache scan.
Linux may hide cwds of non-dumpable user services even from their owner. Install
`pg-process-cwds` root-owned at `/usr/local/libexec/pg-process-cwds` with only
`cap_sys_ptrace=ep` (operator installation: `install -o root -g root -m 0755`
then `setcap cap_sys_ptrace=ep`). This read-only helper accepts no arguments for
cwd discovery and `--references` for reaper process paths. On Linux,
`--hygiene-references` reports a version-1 JSON object with `cwds`, `open_paths`
and `cargo_targets`. Each field contains absolute paths as byte arrays. The
helper selects only the two Cargo target settings from process environments and
emits only the resolved paths. It never starts children.
`PG_PROCESS_CWD_READER` can select an absolute path to an equivalent authoritative
reader. The legacy modes return `[absolute_cwd_paths, build_running_boolean]`.
Host release installs stage the same build of `pg-process-cwds` and
`pg-disk-hygiene` in the user binary directory, with both artifact digests in
the release receipt. The landed deployment for `bin:pg-process-cwds` uses
the host's approved noninteractive privileged commands to prepare the new
reader and atomically replace the root-owned copy. Its readback checks the
artifact, owner, executable mode and capability. Verify both legacy modes
and the new mode before enabling the updated hygiene service. The helper
serves as the fallback after denied direct access and is authoritative in
reader mode. If direct access and the reader fail, hygiene can still use readable
process evidence for owner-private paths when all unreadable processes lack
the ability to bypass that privacy. The fallback counts unreadable processes
owned by the hygiene user in `skipped`. Cleanup still checks readable
references, leases, run ownership, and age. An incomplete inventory that cannot prove
a path idle keeps the path. Apply reports a reader fault as a failed invocation
and includes the named cause in the report and any associated pressure alert.
Inspect the dry run after installing the bridge and binary, then enable apply.

Every invocation with a usable state destination replaces
`~/.local/state/plangraph/disk-hygiene.json` and appends `disk-hygiene.ndjson`.
Collection failures write `alarm:true` and `error` and exit nonzero, replacing
stale healthy reports. `--state DIR` overrides the destination. An unwritable
state directory is a hard error. `--apply --dry-run` is refused.
The report lists active remote receipts and local runs with no checkout in
`skipped`. A pathless local run still protects its own run directory.
An unreadable or malformed local record stops cleanup.
Per-run Cargo targets inside a pool participate in the existing idle sweep.
A live run, a lease, readable process references or a young target keeps the
target. The pool's warm slots keep their existing capacity policy.

### Project protection and removal journal

Add exact repository names and absolute path globs to the JSON array at
`$XDG_CONFIG_HOME/plangraph/protected-projects.json` (default
`~/.config/plangraph/protected-projects.json`). This list adds to the built-in
project protections. An absolute glob covers its resolved directory prefix as
well as the configured spelling. A protected Git owner keeps linked worktrees
at other locations. A protected repository in a run record keeps its per-run
Cargo target after the run ends. Invalid site protection data blocks cleanup.

Dry runs report eligible paths. Actual filesystem removals write to
`cleanup.ndjson` in Plangraph state. Records contain `path`, `repo` (null
for unassigned shared caches), `rule`, `time`, and `event`. A
`removal-started` row is written before the operation, followed by
`removed` or `removal-failed`. A start row without a result marks an
interrupted or unconfirmed removal.

The disk hygiene timer checks terminal native worktrees under the run-state
directory. A checkout must be clean, idle for three days, registered to its
recorded repository, and contained in that repository's local
`refs/remotes/origin/main`. Mounts, pins, process references and writer
locks keep their existing protection. Run records and refs stay available
for the separate approved reaper. When rolling out this version, retire the
old site-local scheduled run-worktree reaper after verifying the Rust dry run.

Install the service and 30-minute timer under `~/.config/systemd/user/` and the
binary under `~/.local/bin`. Set `PG_REPO`, `PG_WORKTREES`, `PG_PINS` in
`~/.config/plangraph/disk-hygiene.env`. Review dry-run output before enabling.
Repeat `--root` for additional worktree roots. Configured worktree mounts and
existing state worktree roots are included automatically. Each filesystem is
compared with its own thresholds. An unavailable root raises the alarm while
the other filesystems are still swept. Set `PLANGRAPH_SPAWN_STATE` when records live
outside the default state directory.
Threshold options are `--alarm-free-bytes` (default `5368709120`, 5 GiB) and
`--cleanup-free-bytes` (default `10000000000`, 10 GB). Use
`--shared-target-cap-bytes` to override the configured cap for one invocation.
These options take byte counts. Alarm must be positive and no larger than
cleanup. JSON reports `free_bytes`, never a usage percentage.
Rule 7.1 requires at least 5 GiB free to start any writer/run on every host and
stopping at 2 GiB free. The spawner owns admission and runtime stopping;
this timer reports pressure and reclaims idle rebuildable state.
Live deployment is separate from repository validation.

The separate daily `pg-worktree-sweep.timer` invokes the report-only
`pg-worktree-sweep --reap`.
Install its service and timer, the binary, mint a mode-0600 unscoped `sweep`
token at `~/.config/plangraph/sweep.token`, run `deploy/bootstrap.sh` to create
`~/.config/plangraph/disk-hygiene.env` (with `PG_SWEEP_CLAIMS_READER`, `PG_URL`,
`PG_TOKEN_FILE`) and `~/.config/plangraph/pins.json` when the token file exists,
and inspect a dry run before enabling; see [pg-reap](pg-reap.md#live-merged-worktree-sweep)
for live protection authority, restore records, and remote-deletion opt-in.

## pg-repo-sync

`pg-repo-sync` discovers direct children of `$HOME/code` with a `.git` entry,
including symlinks. Missing HOME or code directory is silent success. Repeat
`--root DIR` or `--repo PATH` to select checkouts; explicit labels stay as passed.
It fetches origin and silently fast-forwards a clean default branch. Alerts exit 1
and use only `detached`, `other-branch:NAME`, `tracked-changes`, `diverged`, or
`fetch-failed`, including defensive probe failures. No timer is installed here.

`--check-config --host ID --allow-name NAME --allow-email EMAIL` checks local
`core.bare` and identity overrides without writes; repeat allow flags as needed.
Absent overrides inherit the host identity. Drift reports host, path and escaped
values. Add `--sync` to also sync. All inherited `GIT_*` variables are removed.
Explicit paths require their own `.git` and matching Git top level, so a nested
path cannot fetch, merge or inspect config in its parent repository.
Every Git and systemd query is bounded to 60 seconds (lower with
`PG_REPO_SYNC_TIMEOUT_SECS`, minimum 1). Sync fetches origin with prune on every
run, regardless of disk usage; there is no `--apply` mode in this tool.
Running system and user service WorkingDirectory paths (including descendants
of a checkout) protect it from sync. Missing or unreadable unit information
fails closed with a `SKIP` report. Config-only inspection remains read-only.
Repeat `--exclude PATH` to skip a checkout (canonical paths match symlink aliases),
or create `.repo-sync-pin` in it. Both report `SKIP` before any Git operation.
No sync timer is installed or enabled by this change; deployment remains separate.
Systemd's optional-directory `!` marker is decoded; a missing optional directory
cannot protect a checkout. User-manager `~` resolves to HOME; unresolved system
manager homes fail closed. Unreadable unit protection also returns exit 1.

For a dedicated orchestration checkout, add `--refresh-prs OWNER/REPO --notify
/absolute/path/to/notifier` to a single explicit `--repo PATH` sync invocation.
After each successful sync it probes all open `batch-ready` PRs, including drafts,
for conflicts with the new main. Config-only inspection requires `--sync`.
The existing sync protections still apply. Deployment must arrange invocation
on main updates; this change does not install an event listener or timer.

The same sweep is available as `pg-repo-sync refresh-prs --repo PATH --github
OWNER/REPO --notify /absolute/path/to/notifier`. It fetches main once, validates
listed PR heads against origin, and merges that main snapshot in disposable,
detached worktrees. Origin and OWNER/REPO must identify the same repository.
Forks are reported for operator handling. Git's checked-in merge attributes
resolve union paths; other conflicts add `needs-update`, report their paths to
the notifier's stdin. Each failed PR reports `ALERT #N ...` and
makes the command exit 1 while other PRs are still processed. A clean merge is
dropped with its worktree: the sweep never pushes, so a part head behind main is
not re-merged and its CI is not rerun on every main move. The train that takes
the part merges main once, right before its full run. The
notifier is one executable, without shell evaluation; delivery failure exits 1.
Git writes retain normal hook/runtime behavior, without the inspection helper's
hook suppression or its query timeout. No credentials or Git config are changed.

Hook discovery follows each selected checkout's effective `core.hooksPath`
(including inherited and relative paths) and symlinked hook files into their
owning checkout. Targets outside `$HOME/code`, such as a dedicated
`plangraph-hooks` checkout, are included recursively and printed as `HOOK` lines.
Running service WorkingDirectory, ExecStart executable and FragmentPath
checkouts are also listed as `UNIT` lines; existing live-unit protection still prevents their automatic fast-forward.
Pinned and excluded checkouts are not inspected for hook targets.

The `preserve` integration target exercises the repair command directly.
The regular sync target and the repair target share the repository fixture.

During host recovery, run `pg-repo-sync --repo PATH --preserve-tracked` on the
specific checkout. It prints a `RECOVERY` branch that retains the original HEAD,
index, and tracked working files before a fast-forward. The command refuses
divergence, missing recovery evidence, and concurrent tracked changes. Use
`git show RECOVERY_REF:PATH` to inspect saved working content, or
`git show RECOVERY_REF^2:PATH` for its staged version.

Pre-push prints its own checkout HEAD before evaluating pushed refs. If its
locally fetched `origin/main` contains a missing commit older than 24 hours,
it refuses with a stale-checkout diagnostic and the `pg-repo-sync --repo PATH`
repair command. A cached upstream tip older than a day is fetched before
judging freshness;
an unsuccessful refresh refuses the push. Missing commit ages follow main’s
first-parent history, so recent merges of old topics do not cause false alarms.
An old HEAD with no missing upstream commits is current. Gate changes in a topic
branch take effect in the shared hook checkout after they merge into main and that checkout syncs.

## Fleet series history (Rust core)

`pg_worker_core::fleet_series` stores minute samples in
`<state>/fleet/<host>.ndjson` and attributes lost sessions only across adjacent,
reachable samples with an increasing OOM counter. Terminal run records receive a
host-specific `oom_kill_delta`, or null when coverage is unavailable.

Per host, append retains the newest 1,440 samples (24 hours at minute cadence),
limited further to 4 MiB. Reads seek directly to that byte tail and parse only the
newest complete retained rows, so legacy oversized histories do not cause an
unbounded scan. Older rows are discarded; summaries cover only retained data and
run attribution becomes unknown when its baseline has expired. An individual
sample exceeding 4 MiB is rejected without replacing history. Appends take the
existing nonblocking host lock and atomically replace the private history file.

This first slice supplies storage, summaries and run attribution. The reference
branch's collection module, sampler CLI and systemd service/timer remain open;
no timer or live-host action is installed by this slice.


### Package host readiness

Run `pg-host-readiness --project PATH --registry FILE --state DIR` on each
candidate. The registry's `self` entry sets the recorded host. The default
sandbox is `workspace-write`, matching the native Codex writer. The tool
checks configuration trust, login, CLI version, and sandbox startup in a
temporary directory. After startup succeeds, it checks commit access in a
temporary linked Git worktree with both Git directories named as writable
roots. The probes make no model call. Use `--scratch-root` for a
filesystem matching the intended worktree. Readiness accepts configured hooks
with an entry in the user's Codex `[hooks.state]` for the existing source file
and handler. On Windows, either the native or verbatim path spelling can
identify that source file. Codex checks the stored hash at execution. Operators
can also list exact hook commands in `$XDG_CONFIG_HOME/plangraph/codex-hook-allowlist.json`
(default config root `~/.config`). The file is a JSON array of strings. Unknown
hooks and plugin configuration cause a failed check.

In text mode the tool prints `READY` on success and `MISSING` with the check failure on exit
1. It writes both results to
`DIR/package-readiness/HOST/workspace-write.json`. Make each host's latest
record available under the placement command's state directory. `pg-package-host`
placement refuses missing, failed, future-dated, and older-than-120-second
package-readiness records and records for a different host or sandbox. Remote capacity samples come from the
same state directory's `fleet/HOST.ndjson` history.

The structured `--json` report and the saved record include `sandbox_ok` and
`sandbox_error`. Native placement excludes hosts with a failed probe and verifies
startup again on the selected host before creating a worktree. A startup
failure reports `sandbox_unavailable` with the probe diagnostic. The operator
can then review the bwrap AppArmor profile or the user namespace sysctl.

### Three-host writer and review rollout

Use `hosts.json` as the source for placement. Give each target its own host
entry, current main checkout in `repos.plangraph.root`, role-specific
reservations, and memory floor. List the repository IDs approved for SSH
transport in the registry's `public_repos` field. A workstation WSL entry uses
`os: linux`, the Windows SSH endpoint in `ssh_target`, and the distribution in
`wsl_distro`. Set `env.PATH` to the guest's Linux tool path, including the
directory where `pg-spawnd` is installed. Placement, readiness and status
probes carry that PATH through `wsl.exe --exec` and send a JSON step plan on
stdin. Install the matching `pg-spawnd steps` runner on the guest before using
the route. When a registry entry sets `env.PATH`, Python WSL step plans fill
in unset `PG_URL`, `PG_TOKEN_FILE`, `PLANGRAPH_HOST_NAME`, and
`CLAUDE_CODE_SHELL` from the guest's `plangraph.env`. Set `PG_TOKEN_FILE` to an
absolute or home-relative path on the guest. Doctor `skip` rows leave readiness
passing when the remaining checks pass.

Set `placement_fallback: true` on the orchestration host to rank it after ready
workers. Among ready worker hosts, placement uses free memory above each
host's floor. The run record includes the selected host and placement reason.

After merge, install the matching spawner and `pg-host-readiness` binaries on
the three hosts and ensure noninteractive SSH can find them. Configure the
registry on each host so `self` names that host. `host-sync --install-release`
refreshes both projections during installation. After a registry-only edit,
run `python3 -m plangraph.fleet_sync genconfig write` to refresh them immediately.
Restart the affected spawner units. Run
`python3 -m plangraph.spawner.host_ready --json` on each placement origin.
Confirm each host reports a trusted checkout, matching main SHA, working
tools and login, a pre-push test interpreter (the checkout's `.venv`, else
`PREFLIGHT_PYTHON`, else `python3`, resolved as the hook does) with `pytest` and `xdist`, the probe process's umask and the `UMask` of the host's
session `.service` unit (when it has one) keeping the group and other write bits clear, and no failures. Refresh the `host_ready` readiness record before its
ten-minute freshness window expires, and the `package-readiness` record before
its 120-second window expires.

The deploy manifest assigns the `host-ready.service` and `host-ready.timer`
user units to the keeper role. Install the files from `deploy/host-ready/` in
the orchestration user's `~/.config/systemd/user/`, run `systemctl --user
daemon-reload`, then enable `host-ready.timer` with `systemctl --user enable
--now host-ready.timer`. The timer starts a sweep 30 seconds after boot and
60 seconds after the previous sweep ends. Each sweep runs
`python3 -m plangraph.spawner.host_ready` for all registry readiness candidates
and writes `~/.local/state/plangraph/host-ready/<host>.json`. Check the schedule
with `systemctl --user list-timers host-ready.timer` and individual results
with `journalctl --user -u host-ready.service`. Check each host file's `ok` and
`checked_at` fields before relying on it for placement.

Submit a writer and a review from a placement origin and verify both run types
land on the remote Linux worker and on the workstation WSL. Record the run IDs
and selected hosts, then attach a 24-hour sample showing work on all three
hosts. Review requests send their exact base and head as a `diff_ref`.
Unpublished commits in approved public repositories are transferred in a
temporary Git bundle, so testing this path requires no push.

### Fleet worker liveness and maintenance

Run `pg-spawnd worker-liveness --deliver` from the
placement coordinator once per minute. It probes SSH and Tailscale for the
worker and workstation SSH entries in the fleet registry. Set
`PG_TAILSCALE_PEER` in a host's registry `env` if its Tailscale address
differs from the SSH hostname. The SSH result governs placement because
launch uses SSH. The recorded Tailscale result helps diagnose a link failure.

After two misses the worker is refused and `pg alerts` lists an open
finding with the affected run IDs. The probe combines the coordinator's
placed run records with the last available remote inventory. Recovery clears
the finding and records which runs to check. Placement continues to apply its
regular readiness checks after recovery.

An operator or router with coordinator state access can use
`pg-spawnd worker-maintenance HOST END_UNIX_SECONDS` to block placement
immediately. Misses during that window are recorded for host health without
paging routing. A successful probe at or after the end clears the placement
hold. A host that still fails remains unavailable. An inventory-only host
needs an active worker configuration before it can receive placement.

The versioned `pg-worker-liveness` service and timer use a coordinator
`worker-liveness.env` with
`PLANGRAPH_SPAWN_STATE`, `PG_URL`, `PG_TOKEN_FILE` and
`PG_HOST_LINK_SENDER`. Use a Keeper system or router principal and place
both updated binaries on the service PATH. The liveness command delivers
through the host-link watchdog outbox and retries pending events. Events
with a permanent payload refusal move to `watchdog/rejected`. Use one
coordinator timer for the fleet to avoid redundant SSH monitors.

### Oversight handoff

On the keeper host, `plangraph oversight run --due` evaluates local spawner run
records, native writer push refusals, failed jobs on open main-bound PR heads,
and failed user units. Failures are grouped by normalized reason over the
preceding 24 hours. A currently failed unit stays visible until it recovers.
An unreadable source produces a blind finding.

To link a fix, copy the finding's `evidence.signature` from the JSON inbox into
the open keeper item's description or note on a line beginning
`Friction-Signature: `. The same line in a `plangraph lessons seen` note
acknowledges a known recurrence. CI Watch's open fix items also cover their
matching jobs. Use `plangraph oversight ack ID --item KEY` to acknowledge a
finding in the local inbox.

Train failure attribution can also use named failures in the local CI Watch
ledger that match a train part's frozen PR and head.

Resume digests can call `plangraph oversight inbox --role overseer --open`.
CI Watch sends same-attempt Rust timeout advisories to this inbox after a
successful CI run. The finding includes the run, attempt and test timings.
Handoff checks can call `plangraph oversight handoff-check`, which exits 2 and
prints unresolved findings when friction is unacknowledged or coverage is incomplete.

For a green PR into main, the inbox and resume digest print
`READY <pr> <head> since <time>: merge?` after an hour with both exact-head
acceptance and green required checks. This includes the train PR itself.
Run `plangraph land-train waiting --repo DIR` to see the
current state and age of the repository’s accepted heads, including those with
draft, red, conflicting, or missing pull requests. An acceptance voided by
policy is queued for native recheck on its owning worker. Without a local
owner, the finding links to a durable review request for manual dispatch.
A green PR remains pending while the forge computes mergeability.

`alpha.intake` reports writer heads that have waited 15 minutes outside alpha,
merge conflicts, and red joined checks. The feeder check reports writer places
that have sat idle alongside ready work for 15 minutes.

Fast checks use a warm check slot or a private temporary target. When a caller
opts into waiting for a warm slot, the admission record names the lock, holder
PID and run. The final record includes waited milliseconds. The `cargo.queue`
oversight check reports a host when an active wait exceeds five minutes, a
finished wait exceeds ten minutes, or the last hour's wait time exceeds build
time. For long active waits it includes the waiting runs, lock holders and
available local CPU, RAM and disk readings. Queue reads expire inactive
records after seven days and preserve usable samples alongside unreadable rows.

The scheduled oversight observer runs independently of the Keeper service
check. Friction sources have independent deadlines and an unreadable source
adds a blind report alongside the available evidence. A missing tracking
source labels observed failures with unknown link status.

The feeder's `codex-pool-underuse` oversight finding reports a Codex window
below 70% of its observed usage pace when implementation or review work is
ready. Its evidence includes the window and the tick's admission count.

### Overdue retirement and operator work

The keeper host sends `retirement.overdue` findings to
`plangraph oversight inbox --role attended-impl --open`. Give oversight
`PG_OVERSIGHT_DECISIONS_LOG` pointing to the authoritative decisions table with
a `By` column, and the same `PG_URL` and `PG_TOKEN_FILE` used for keeper reads.
`PG_ALPHA_REPO` selects the checkout whose committed `configuration/retired.toml`
and source are inspected. The check reports remaining matches after seven UTC
days and items with a verified operator decision and no recorded start after
48 hours.
