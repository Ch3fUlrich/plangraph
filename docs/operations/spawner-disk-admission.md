# Disk admission and Cargo cache limits

## Build mounts

Set `PLANGRAPH_BUILD_MOUNTS=/mnt/work-extra` on a worker with one additional
filesystem. List separate work mounts in preference order, for example
`PLANGRAPH_BUILD_MOUNTS=/mnt/work-a:/mnt/work-b`. Each entry must be an absolute,
canonical Linux mount point on a different device from its parent. Spaces in
names are preserved. The launcher skips missing, read-only and unsafe mounts.
It never creates the mount directory.

Admission chooses the verified filesystem with the most free bytes. The first
listed mount wins a tie. An eligible filesystem must have at least 5 GiB free
and meet `PLANGRAPH_DISK_MIN_FREE_PERCENT`, which defaults to 10 and accepts
percentages from 1 through 99. A nonempty list with no eligible mounts refuses
with `disk_low` and lists the bytes or rejection reason for each configured
path. Unset or empty lists use `PLANGRAPH_CARGO_TARGET_DIR` or the conventional
`~/.cache/plangraph/cargo-target` cache. Worktree placement is independent.

Each run keeps its admitted primary at `<mount>/plangraph/cargo-target`. Ordinary
and review slots use the sibling `cargo-target-pool`. A later run may choose a
different disk and use the idle or empty cache already there. Disk hygiene
discovers all configured, present build pools, including disks below the build
admission floor. It reports offline or read-only roots and keeps paths protected
by leases. At 32 GiB per slot, two full three-slot ordinary pools can retain
about 192 GiB, plus private outputs, review caches and transient overshoot.

Writers record `cargo_build` with the chosen mount, primary and admission
samples. A resume retains its placement and rechecks the filesystem identity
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
`cargo_target_cap`, which names the measured cache path. Native writer reviews use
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
where `<target>` is the expanded, absolute shared target path. Both
`host_ready.py:cargo_lease` and `pg-disk-hygiene` use this exact name and POSIX
flock. Runs hold shared leases. Timer ranking takes an exclusive lease for
each slice, and the selected candidate keeps its lease through the final proof
and removal. Hygiene reports a held lease and keeps the candidate. The lock
file stays in place after release.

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

When every Cargo pool slot is leased, `plangraph fast-checks` waits up to 30 seconds
for a slot. It reports exhaustion if every slot stays busy.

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
