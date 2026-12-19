# Disk admission and Cargo cache limits

## Build mounts

Fast checks and suites use the shared compiler cache with incremental mode off.
A leased numbered slot retains its checkout and Cargo target between runs.
Writers use their own target on the admitted build mount and retain incremental
state across turns. See [host compiler cache setup](../host-tools.md).

Set `PLANGRAPH_BUILD_MOUNTS=/mnt/work-extra` on a worker with one additional
filesystem. List separate work mounts in preference order, for example
`PLANGRAPH_BUILD_MOUNTS=/mnt/work-a:/mnt/work-b`. Each entry must be an absolute,
canonical Linux mount point on a different device from its parent. Spaces in
names are preserved. The launcher skips missing, read-only and unsafe mounts.
It never creates the mount directory.

Legacy mount lists default to the verified filesystem with the most free bytes.
The first listed mount wins a tie. An eligible legacy filesystem needs at least
5 GiB and 10 percent free by default. Host profiles supply their build selection
rule and each drive's `min_free_gb`. Set `PLANGRAPH_DISK_MIN_FREE_PERCENT` to
apply a percentage floor from 1 through 99. A nonempty list with no eligible
mounts refuses with `disk_low` and reports the bytes or rejection reason.
Invocations that allow legacy placement use `PLANGRAPH_CARGO_TARGET_DIR` or
`~/.cache/plangraph/cargo-target` when the list is empty. Worktree placement
is independent.

Each run keeps its admitted primary at `<mount>/plangraph/cargo-target`. Ordinary
and review slots use the sibling `cargo-target-pool`. A later run may choose a
different disk and use the idle or empty cache already there. Disk hygiene
discovers all configured, present build pools, including disks below the build
admission floor. It reports offline or read-only roots and keeps paths protected
by leases. At 32 GiB per slot, two full three-slot ordinary pools can retain
about 192 GiB, plus private outputs, review caches and transient overshoot.

Writers record `cargo_build` with the chosen mount, primary and admission
samples. Fresh admission rechecks current headroom when it keeps a previewed
mount. A resume retains its placement and rechecks the filesystem identity
and admission floor. A running build rechecks identity at managed operations.
If that identity is lost, it reports `disk_low: pinned work mount unavailable:`
with the mount path. Keep retired mounts configured until their caches are
reclaimed or removed during decommissioning.

### Per-worker rollout

Install matching worker tools before setting the mount list. Add the assignment
to the per-worker `plangraph.env` read by receiving readiness, the feeder and
disk hygiene. Give the long-lived worker the same setting through its existing
environment file or user-unit drop-in. In that effective environment, run
`pg-spawnd host build-target` before exporting its `primary` as `CARGO_TARGET_DIR`
for `host-sync --install-release`.

After rollout, retain an accepted run record with `cargo_build` and compare its
admission samples with the selected mount. Confirm the filesystem with
`df -PB1 -- "$CARGO_PRIMARY"`. After an operator-observed restart with a mount
unavailable, run the bridge again and confirm it names the missing mount and
leaves its placeholder untouched. Retain the `pg-disk-hygiene --dry-run` output
from the service environment and verify that both present build pools appear
when they contain Cargo artifacts.

Pre-push uses the placement or configuration in its invocation environment.
Without a pin, build mounts or a target override, its shared target and
`policy-bin` use the conventional cache, and eligible private preflight output
goes beside it. Bare Cargo without target or build-directory configuration still
writes `rust/target` on the checkout filesystem.

Disk admission uses the production Python CLI/MCP path (`seat_spawn.admit` and
`overflow`), alongside RAM admission. `PLANGRAPH_DISK_FLOOR_GB` defaults to 5
(GiB). With `work_drives` configured, an unnamed local run launches from the
first configured path that is a Git checkout with enough free disk. Immediate
and queued admission both pass this checkout to the launcher. If no configured
path is a launchable Git checkout, admission reports that configuration error.
A run with `--cwd`, card `cwd`, `diff_ref.repo`, or `repo` is pinned, and its
checkout uses its configured floor or falls back to the first matching
filesystem floor. Both paths also check the Cargo target, run state, supervisor
tree, and worktree root filesystems. Before refusing `disk_low`, admission cleans idle rebuildable caches
(`shared_cargo_target`, its pool slots `<target>-pool/slot-N`, `~/.cache/pg-target-po`,
`~/.cache/pg-target-warm`, and idle worktree `rust/target` directories) once and re-measures free space; a
persistent breach records a `disk-hygiene.json` floor alarm (`alarm: true`).
A refusal reports `disk_low` and measured GB and uses RAM's overflow
or queue mechanism. Remote readiness uses `disk_floor_gb` (default 5) and
optional `work_drives`; the receiving spawner also checks live disk before launching.

Writers, fixers, and reviews without a worker lease receive the admitted Cargo
placement in `CARGO_TARGET_DIR`.
Spawned builds also use host-configured cache variables. See the sccache
settings in [Worker disk rollout](worker-disks.md).
Caller and per-worktree target overrides are replaced; children also receive
`CARGO_INCREMENTAL=0`. The cap uses the first valid nonnegative GiB value from
`PLANGRAPH_CARGO_TARGET_CAP_GB` or the host file `cargo-target-cap-gb` under
`$XDG_CONFIG_HOME/plangraph` (default `~/.config/plangraph`). It defaults to
32 GiB per target or pool slot, above the measured 20.9 to 25.9 GB of a cold
full-workspace debug test build. Post-run trimming targets 75% of the cap by
evicting eligible [idle variants](../host-tools.md#rust-host-tools-disk-hygiene), oldest first.
If the target is still above the cap, trimming can remove Cargo-marked debug
profiles. Over-cap busy hosts refuse a building role with
`cargo_target_cap`, which names the measured cache path. If a conflicting lease
blocks native push preflight, the receipt identifies the holder PIDs visible to
the Linux worker. The receipt reports when the worker cannot verify a PID.
Native writer reviews use
a disposable Cargo target alongside the exact-head checkout on a worker. The
free-space floor applies to reviews, which are exempt from the shared cap. Idle hosts clear the shared cache before
checking free space. A run keeps the
host busy only while a recorded child or supervisor pid is alive (or it has survivors): ended,
`timed_out`, `stalled` and `queued` records, and `running` records whose recorded pids are all gone, do
not (ps marks the latter `stale`). Cleanup takes the exclusive cargo lease and waits up to
`PLANGRAPH_CARGO_CLEANUP_WAIT_S` (default 30) for live builds before it refuses with `busy or cleanup
unavailable`; it never deletes under a held lease.
The same reclaim (`host_ready.reclaim_cargo_target`) also prunes `cli-tests/<checkout hash>` builds to
the newest `PLANGRAPH_CLI_TESTS_KEEP` (default 3), none untouched for 24 h; `tools/preflight.py` runs it
before the pre-push hook builds (lease wait 5 s, then skipped), so the push cache stays under the cap.
Native pre-push measures the same shared slot contents before and after reclaiming
artifacts. The host runs this preflight after releasing the writer's lease and
before starting Git. If reclamation is blocked by a lease, an active build, or
a Git directory in the target, the run records the refusal and the accepted
head for a push-only retry. Legacy private run targets contribute to the
filesystem free-space check.
An independent one-second runtime sample reaps runs at the shared cap or below
2 GiB free (rule 7.1). Sampling permits transient overshoot between measurements;
it is not a filesystem quota. Building artifacts are never deleted; idle admission
reclaims the cache after all run leases close. A disk stop is terminal for the
whole dispatch, leaves provider health unchanged, and waits for process-tree
verification and lease release before collection returns.
Shared leases cover spawned processes and exclude cleanup, even before
the run record is saved (POSIX flock; Windows shared read handles).
Use a dedicated cache directory, never a source directory.
The shared lock contract is a sibling file named `<target>.plangraph-lock`,
where `<target>` is the expanded, absolute shared target path. The Python
launcher and Rust Cargo pool use POSIX flock on Unix and matching file sharing
modes on Windows. Runs hold shared leases. Timer ranking takes an exclusive
lease for each slice, and the selected candidate keeps its lease through the
final proof and removal. Hygiene reports a held lease and keeps the candidate.
The lock file stays in place after release.

Hygiene resolves `PLANGRAPH_CARGO_TARGET_DIR` with the same home expansion and
absolute-path rules as `host_ready.shared_cargo_target`, defaulting to
`~/.cache/plangraph/cargo-target`; it also checks `~/.cache/pg-target-po`.
Its alarm triggers at 75% used or under 5 GiB free. Cleanup starts at 80% used
or under 10 GB (decimal) free.
`pg-disk-hygiene` checks ignored `target` and `node_modules` roots and nested
`__pycache__` and `.pytest_cache` directories in eligible idle worktrees.
Tracked cache files and protection records
prevent reclaim. Hygiene also removes detached `*-fast` worktrees after
two hours without writes, including on disks above the cleanup threshold.
It checks process references again before removing a tree and requires its
commit to remain reachable from a Git ref.

### Native writer disk-floor watchdog

The supervisor rechecks a low reading on the named path before stopping the writer.
After a recovered reading it samples the writer's filesystems again and confirms
any new low reading on its named path. A confirmation above 20 GB counts toward
the host's one-hour watchdog window, at most once per floor check. On the third
such observation, the supervisor emits `DISK-LOW-CONTRADICTION` with the run ID,
limiting path and both byte counts.

### Fast-checks Cargo pool admission

`plangraph fast-checks` leases an idle secondary slot and uses its persistent
checkout. When no warm check slot is available, it starts immediately with a
temporary target and a disposable checkout. Every native writer uses its own
run target independently. The fleet checks disk headroom before placing a
check. Pool sizing uses shared Cargo artifacts, and private run targets
affect the free-disk reading only.
Cargo seed copies hold leases on unique scratch directories. The pool sweep
reclaims an abandoned copy after one hour of inactivity.

Setting `PG_FAST_CHECK_SLOT_WAIT_S` replaces the temporary-target fallback with
a wait for a warm slot. It accepts whole seconds from 0 to 7200 inclusive.
A value of 0 tries once and exits 75 if the slot is unavailable.
Contention and timeout logs show each recorded holder's run ID, PID and lease
age, or report an unreadable lease. The check also reports elapsed slot wait
time. On timeout it exits 75 before running checks and publishes no receipt.
See [Fast-checks Cargo pool waits](../contributing/LE-FAST-CHECKS-POOL-SLOT-WAIT-REFUSES-THE-STAMP.md).

Native writer checks use immediate admission. Busy outcomes from a remote
older worker can trigger local placement for the same head. Other busy
outcomes retry the same placement with backoff. Three busy attempts leave the
writer with `result=BLOCKED`.

### Historical slot 0 incident and wall time (2026-11-27/28)

At the time, the pool leased the first idle slot exclusively, including slot 0
when the pool was idle. Slot 0 was also the writers' shared target. A fast-checks
run held slot 0 from its first to its last Cargo step, so writer launch and
resume could fail with `CARGO_TARGET_DIR: shared cache is being reclaimed`.
On the workstation, a run with a stopped (`T`) Cargo child held slot 0 for
2 h 55 min. The slot wait then had a 30 s limit.
`cargo-pool-lock-waits.jsonl` recorded 0 s of Cargo lock wait on every measured
build, and no measured run log showed a slot wait.

Wall time per run (workstation, 32 cores, no sccache; selector output decides the size):

| Selector | Wall | Clippy | Test compile | Test run | Other |
| --- | --- | --- | --- | --- | --- |
| no Rust (`rust=false`) | 33 to 96 s | 0 | 0 | 0 | scrub 15 to 26 s, affected tests 23 to 51 s |
| `rust=true full=false`, few crates | 583 s | 152 s (26%) | 367 s test step (63%, compile and run not split) | | 54 s |
| `rust=true full=false`, `pg-spawnd` | above 2400 s (timeout) | 336 s | 939 s | 965 s | 64 s |
| `rust=true full=true` | 1915 to 2131 s | 10 to 15% | 44 to 45% | 37 to 42% | 4% |

On dell (12 cores), full runs took 1265 to 1665 s and `pg-spawnd` runs took
660 to 696 s, with 18 crates compiled and 250 to 310 s of test runtime. "Test
compile" is the test step wall minus the sum of the `finished in` times of its
test binaries. Four `pg-worker` test binaries used 124 s, 137 s, 63 s and 59 s of
runtime (`admission_policy_guard`, `admission_policy_guard_probes`, `e2e`,
`process_crash`). A full run printed 471 to 962 `Compiling` lines, with each local
crate compiled up to 9 times (clippy, test and build profiles). The warm shared
target on the workstation held 1.4 GB, so the runs started nearly cold.
Neither measured host had sccache installed. The 300 s wall budget records
overruns in the receipt (`budget overrun wall_ns=... limit_s=300`). A green head
can still pass after an overrun.

### Cache maintenance

Pre-push preflight also pins the shared target, disables incremental builds and
holds its shared lease while Cargo runs. Cap checks run before and after each
Cargo command. They count allocated blocks once per file inode. A non-Rust
lane push with a current cached policy executable stages it under a read
lease without invoking Cargo. Native Codex launches pin the same target; briefs forbid private
targets. Continuous cap sampling in these two paths and exact-head fast-check
stamps remain open.

Worktree cache cleanup requires a clean worktree idle for over 24 hours.
Under pressure the timer can reclaim Cargo-marked private targets in approved
cache and scratch locations and ignored, untracked `rust/target` directories
in registered worktrees after 30 minutes without writes. Pins, live run records,
process references, foreign ownership, leases and mount boundaries protect
individual candidates. Admission and post-run trimming retain their existing
host-wide build checks.

Pool trimming can keep a shared debug profile and evict a stale build unit
within it. The timer rechecks the newest unit before removal. A slot total
cut short by the deadline is treated as incomplete unless the bytes already
observed exceed the cap.

## Controlled build reuse fixture (D-7070 X0)

The December 2, 2026 workstation comparison used the stock fast-check CLI at
c031f12b5e9ec655d4695d4e8959761961f6c51c and Cargo 1.100.0 on Ubuntu WSL.
The two fixture repositories had identical committed trees and one leaf source change.
Each arm used its own private slot 0 target, one Cargo job and no compiler wrapper.
Both arms ran the independent control test and the same Cargo checks.
The disposable arm used the owned CLI. The stable arm kept one fixture-only linked
checkout and used the interactive CLI. Write bytes are the Linux process-tree counter
delta, including source checkout work and excluding trace retention.

| Arm and head | Wall seconds | Bytes written | Dirty packages | Cold packages | Raw stderr SHA-256 |
| --- | ---: | ---: | --- | --- | --- |
| disposable A | 0.813012 | 34,234,368 | none | pg-jail, reuse-control, reuse-leaf, reuse-user | `e15fbcd8ad04eb0e8a2ad83f8716fa69d4913afd79191b40c5c9b1261f318272` |
| disposable B | 1.236654 | 34,226,176 | pg-jail, reuse-control, reuse-leaf, reuse-user | none | `62425a882d4e4891314547361300789e8f463e6be38850236eba4cdab2c1f611` |
| stable A | 1.160509 | 34,209,792 | none | pg-jail, reuse-control, reuse-leaf, reuse-user | `4b56c87254b06ed177f498f24957511c7a04330aff007ab5c403fd50e8cd6902` |
| stable B | 0.539067 | 14,745,600 | reuse-leaf, reuse-user | none | `83943a41b8f1169ce8cfb27e04a238578a9281d203cecfc8f5d730556cb9f35b` |

D1 keeps the stable slot for implementation and further verification. Stable B dirtied
exactly the leaf and its dependent. Disposable B also dirtied both independent crates.
The two A runs were cold. This fixture provides one pair of warm runs.
The separate 20-run deployed comparison and its baseline remain unmeasured.

Run the ignored fixture with the admitted private target and toolchain.

```sh
cargo test --manifest-path rust/Cargo.toml -p plangraph-cli --test fast_check_slot_reuse measure_checkout_reuse -- --ignored --exact --nocapture --test-threads=1
```

## Dell data-drive handoff (D-5122)

`SKIPPED plangraph:DELL-DATA-DRIVE` in batch84-disk. The fleet host policy and
`dell_writer.remote.sh` live outside the Plangraph checkout used for this batch.
The batch review directory holds the skip reason in `STATUS` and the
repository-only follow-up `DELL-DATA-DRIVE-POLICY` in `slices.json`.

The follow-up covers registry and launcher paths for worktrees, writer and seat
scratch, Cargo, pip, npm and uv caches, run records, and the OpenCode archive.
It also covers the `/mnt/data` entry in the D-5118 disk check and a per-path
backup and rollback mapping. Deployment evidence includes the backup inventory,
one probe that shows the resolved paths, and ten runs with disk usage readings
for `/` and `/tmp` before and after.

A leased Cargo command samples the pool's busy slots at launch. Each gets the
effective CPU count divided by the busy slots, with a floor of two for both
`CARGO_BUILD_JOBS` and `RUST_TEST_THREADS`. Explicit environment values win.
On Linux the build runs at niceness 10 or lower scheduling priority.

Native writer admission resolves on the receiving host. It looks up the local
registry's `self` entry and reads that host's build drives from
`configuration/hosts/<id>.toml` in its registered product checkout. The profile
takes precedence over the registry's build mount environment and the invocation
environment. A native writer requires a configured build mount, including when
it resumes a run that previously used an unmounted Cargo target. A missing
setting produces a `disk_low` refusal naming the host. The ordinary host probe
also reads the profile so CLI, MCP and service launches see the same drives.

Build readiness probes leave the round-robin cursor unchanged. The receiving native
writer advances it when admitting a new build mount. Maintenance inventory
uses the configured environment mount list if the registry or profile is
unreadable.

Seeding a run uses a shared lease on the primary target while Cargo's own
locks protect active build output. The copy is capped at 4 GiB and admission
also checks the space above the writer's start floor.

Fast-check dispatch uses the sampled one-minute load and rejects hosts with
more than 0.7 load per available processor. The dispatch log records each
attempt's host, attempt number and verdict.

## Native writer capacity waits

Native writer turns and local Cargo checks share the existing host build slots.
Slot count follows the configured CPU, RAM and measured work-drive capacity.
The run keeps its private Cargo target between turns and releases its build
slot when the active command finishes. The batch runner saves the terminal
record before reclaiming the target. A failed final worktree check is saved
with the diagnostic and the run still releases its target.

When a slot, target lease, review seat or exact-head CI result is pending, the
supervisor keeps the current head and waits. The run record's `capacity_wait`
contains the phase, reason, start time and retry number. The owner remains
running and cancellable during the wait, retaining its item claims. Parking
sets `writer_place_released`, so the feeder excludes the run from writer-place
occupancy until the wait clears. A successful admission records the finished
wait. A cooperative writer stop interrupts the next retry boundary.
[Writer-place record](../../rust/pg-spawnd/src/native_writer_stage.rs#L51-L55)
and [feeder occupancy](../../rust/plangraph-cli/src/feeder/sources.rs#L256-L262).
