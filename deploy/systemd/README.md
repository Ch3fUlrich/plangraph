# plangraph systemd units

Use `systemctl --user` for the user units below. The WSL cache guard uses
a root system service and timer.

## 0. The deploy manifest

`deploy/manifest.toml` is the one table of what runs where. Every Git-tracked unit file under `deploy/` (any depth;
service, timer, socket, target, mount, path and the other systemd unit types, and their `*.in` templates) and every
binary target Cargo lists for the `rust/` workspace is named there. Coverage names a unit file by its path under
`deploy/` (`systemd/foo.service`, `pganchor/pganchor.socket`, `foo.service` for `deploy/foo.service`), so the same
file name in two directories needs two entries (`dir = "<subdir>"` outside `deploy/systemd`, `dir = "."` for
`deploy/` itself).

- A unit family lists its files, scope, host roles (`keeper`, `worker`, `wsl`, `all`), the env file names it reads
  (never values; `%i` for the instance of a template; a file outside the config directories as its absolute or `%h` path, spaces allowed: systemd reads the rest of the line as the path and does not unquote it) and its first-run check. A family whose files are templates
  (`*.in`, or `@ROOT@` placeholders) names its `[unit.installer]`: the tracked script (`via`), the command it runs (`step`), the unit names it writes
  (`renders`) and the installed timer or service it enables (`enable`); the family's `files` are sources, `enable`
  and `renders` are the installed names.
- A binary lists its package, bin, host roles and, in `install_paths`, every path a consumer runs it from, each with
  its roles; no list means only `~/.local/bin/<bin>`, and a binary run from two places lists both.
- A host lists its roles in `PG_HOST_ROLES` or in `~/.config/plangraph/host-roles`; the manifest holds no host names.
- `not_deployed = "<reason>"` is the only way to leave a unit or binary out.

Two commands check it, and both are needed because the first filter matches test names only:

```sh
cargo test --offline --locked --manifest-path rust/Cargo.toml -p plangraph-cli deploy_manifest
cargo test --offline --locked --manifest-path rust/Cargo.toml -p plangraph-cli --test deploy_manifest
```

They fail for a unit file or binary target the manifest does not name, for an entry whose file is not tracked, for a
program a unit runs (`Exec*`, any directory) from a path its binary entry does not declare for the unit's roles, for an
`EnvironmentFile` its entry omits, and for a template or `@NAME@` placeholder unit without an installer or with an
installer script Git does not track. An invalid escape, NUL, or invalid UTF-8 in
an executable path stops the scan with the unit and line number. Nothing in them reads systemd. The
tables below describe the units; the manifest decides where they are installed.

`plangraph deploy-status` shows how long an entry has been observed not live.
An unreadable sample leaves the host's status unknown and preserves pending
ages for its next successful sample. The landing guard still refuses an
unverified host.

## 1. Files

| File | Role | Host |
| --- | --- | --- |
| pg-snapshot-pull.service | reader-host local plan copy refresh every 5 min | reader host |
| pg-snapshot-pull-health.service | journal alert when a failed pull leaves a missing or stale local copy | reader host |
| pg-snapshot-pull.timer | timer driving pg-snapshot-pull.service every 5 min | reader host |
| og-memory-copy.service + .timer | Refreshes the private Omnigraph outage copy every 15 min. Check age with `og-memory doctor`. | Linux hosts with Omnigraph configured |
| pg-host-link.service + .timer | Tailscale link to the coordinator | worker host |
| pg-host-ssh-link@.service + @.timer | SSH link and outage evidence for each configured worker | coordinator |
| pg-ci-watch.service + .timer | Rust CI failure scan and keeper fix tasks every 5 min; see [CI watch](../../docs/ci-watch.md) | CI watcher host |
| pg-merge-close.service + .timer | `plangraph merge-close --keeper-scope` applies eligible merged items every ten minutes through Keeper. The first explicit full run seeds the durable cursors. The service uses `PG_URL` and a system `PG_TOKEN_FILE`. See [scheduled Keeper merge close](../../docs/keeper-operations.md#scheduled-keeper-merge-close). | keeper host |
| pg-merge-close-continue.service + .timer | Continues an outstanding pass from the legacy `--scheduled` command within its freshness window. | keeper host |
| pg-reconcile-merged.service + .timer | Hourly proposal-only dry run using a system Keeper token. Routing reads the `reconcile-merged` batch line from the service journal and the latest `watch.json` in the unit's state directory. | keeper host |
| pg-route-shadow.service + .timer | daily `plangraph route-shadow --days 14 --out-dir` at 00:20 UTC: one `route-shadow-YYYY-MM-DD.json` in `~/.local/state/plangraph/route-shadow` with the static-versus-utility rows, the pinned share and the failure rate per group; needs `PG_URL` and `PG_TELEMETRY_TOKEN_FILE` (a token file path) in `plangraph.env`; see [routing](../../docs/routing.md#route-shadow-comparison) | keeper host |
| pg-throughput-ready.service + .timer | Read live Keeper readiness every minute for the [throughput report](../../docs/throughput-telemetry.md) | keeper host |
| pg-five-numbers.service + .timer | Publish the [weekly landing metrics](../../docs/weekly-five-numbers.md) to telemetry and the evidence directory on Mondays | keeper host |
| pg-lane-cleanup.service + .timer | daily `plangraph lane-cleanup --apply` (delete merged, in-main-by-patch and recorded-superseded `lane/*` heads) and `close-probes`; needs `lane-cleanup.env` (`PG_GH_REPO`, `PG_LANE_STATE`, `PG_LANE_DELETE_REMOTE`) and the land App remote; see [lane lifetime](../../docs/lane-lifetime.md) | land host |
| plangraph-keeper.service | Persistent daemon launched by `plangraph keeper-policy serve-merge-refresh`. Set `PG_KEEPER_PYTHON` for a virtualenv. | keeper host |
| pg-keeper-backup.service + .timer | daily keeper schema dump (newest 14 verified kept, ledger, restore test); see [keeper backup](../../docs/keeper-backup.md); needs `~/.config/plangraph/keeper-backup.env` (mode 0600, template `keeper-backup.env.example`) | keeper host |
| plangraph-projector.service | continuous projector run loop (30 s poll): attempts reach the keeper | keeper host |
| plangraph-projector-reconcile.service | one nightly run: reconcile open Temporal workflows vs keeper state | keeper host |
| plangraph-projector-reconcile.timer | nightly timer (03:30) starting the reconcile service | keeper host |
| plangraph-oversight-check.service + .timer | Keeper digest and `projector_alarms` every 30 min, after host oversight | keeper host |
| pg-oversight.service + .timer | Host findings and inbox heartbeat every minute | hosts with the timer installed |
| plangraph-quota-alarms.service + .timer | quota 50/75/90 % alarms from the gateway quota_snapshots to routing every 15 min (read-only; require `QUOTA_SNAPSHOT_DB` in `~/.config/plangraph/quota-alarms.env` to a read-only mount or copy of the gateway sqlite so no docker group is needed; the service fails if this setting is missing; `systemctl --user enable --now plangraph-quota-alarms.timer` on the gateway host after copying both files) | gateway host |
| plangraph-review-probe.service + .timer | probe every routed review leg in catalog rank order with a tiny OK prompt every 15 min (31 min maximum per run), booking down legs that fail and emitting a one-time `missing_manage_key` alert via `pg-spawnd check-manage-key` | spawner host |
| plangraph-render.service | one tick: follow the gated head, render the static page, check the stamp | render host |
| plangraph-render.timer | timer driving plangraph-render.service every 5 min | render host |
| pg-wsl-cache-guard.service + .timer | sample Windows free physical memory every three minutes and reclaim WSL page cache below the configured floor | WSL worker, system units |
| render.env.example | environment template for plangraph-render.service (paths, not secrets) | render host |
| plangraph-render.service.d/kg.conf.example | drop-in example: knowledge-graph sidecar endpoints | render host |
| plangraph-render.service.d/live-tree.conf.example | drop-in example: override the live tree location | render host |

## 2. Install (keeper host)

```sh
mkdir -p ~/.config/systemd/user
cp plangraph-projector-reconcile.service plangraph-projector-reconcile.timer ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now plangraph-projector-reconcile.timer
loginctl enable-linger "$USER"
```

Linger makes the timer fire with no login session. A user timer cannot wake a suspended host; `Persistent=true` runs a missed
nightly pass at the next start.

## 3. Verify

```sh
systemctl --user list-timers plangraph-projector-reconcile.timer
systemctl --user start plangraph-projector-reconcile.service
journalctl --user -u plangraph-projector-reconcile.service -n 20
```

The last stdout line is one JSON object with `raised`, `cleared`, `open_alarms`, `counts`.

## 4. Paths

- Edit `WorkingDirectory`/`PYTHONPATH` if the checkout lives elsewhere.
- `keeper.json` is the same file the keeper daemon reads.
- Optional `projector.env` (`%h/.config/plangraph/projector.env`) for `TEMPORAL_ADDRESS`/`TEMPORAL_NAMESPACE`.

## 5. Alarms

A mismatch becomes an open row in `projector_alarms` (`cleared_at IS NULL`); the next pass clears it when the condition is gone. See `docs/projector.md` "Operations".

## 6. Deploy note

This lane ships files only; install on the keeper host is a separate, gated deploy step.

## 7. Projector run loop

Install:

```sh
mkdir -p ~/.config/systemd/user
cp plangraph-projector.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now plangraph-projector.service
```

Linger is covered in section 2.

Verify:

```sh
systemctl --user status plangraph-projector.service
journalctl --user -u plangraph-projector.service -n 20
```

Restart check:

```sh
systemctl --user kill -s KILL plangraph-projector.service
```

After `RestartSec` (5 s) status shows active again; `Restart=on-failure` restarts the loop on a signal exit.

Notes:

- Reads the same `projector.env` (`%h/.config/plangraph/projector.env`) as the reconcile service.
- Does not replace the nightly reconcile timer.
- Production placement stays with the release/deploy item.

### Worker SSH link

Install `pg-host-link` in `~/.local/bin`. Install both
`pg-host-ssh-link@.service` and `pg-host-ssh-link@.timer` in
`~/.config/systemd/user/`. Each instance reads
`~/.config/plangraph/host-links/<worker-id>.env` with
`PLANGRAPH_SPAWN_STATE`, `HOST_LINK_OBSERVER`, `HOST_LINK_SSH` (the exact SSH
destination callers use), and `HOST_LINK_PEER` (the Tailscale hostname, DNS
name, or address). Run `systemctl --user daemon-reload` and
`systemctl --user enable --now pg-host-ssh-link@<worker-id>.timer`.
Use `pg-host-link ssh-status STATE_ROOT DESTINATION` before an SSH step to
report a confirmed outage. The local journal logs the evidence for host L1.
The monitoring user needs read access to the `tailscaled.service` journal.

On workers, install `pg-host-link.service` and `pg-host-link.timer` and set
`PLANGRAPH_SPAWN_STATE`, `HOST_LINK_ID` and `HOST_LINK_PEER` (the coordinator
peer) in `~/.config/plangraph/host-link.env`. Run
`systemctl --user enable --now pg-host-link.timer` after daemon reload.

The existing stall-watchdog timer delivers the outbox. In its
`~/.config/plangraph/watchdog.env`, move the existing bridge argv to
`PLANGRAPH_WATCHDOG_FALLBACK` and set `PLANGRAPH_WATCHDOG_DELIVERY` to the JSON
argv for `plangraph host-link-deliver`, using the binary's absolute path.
Set `PG_URL`, `PG_TOKEN_FILE` (a principal allowed to post keeper messages),
and `PG_HOST_LINK_SENDER` (that principal's name). The keeper endpoint must be reachable independently of the link under
test. Successful delivery uses the watchdog event ID as the keeper message ID.

Read-only SSH waiters can use
`pg-host-link ssh-wait STATE_ROOT DESTINATION -- COMMAND [ARG...]`. It retries
SSH transport failures up to three checks and reports the confirmed outage
time when the monitor has one. Use `ssh-status` to guard steps with side effects.
`pg-package-host --state` uses the same state directory to queue launches when
the selected SSH route has a confirmed outage.


## Host release binaries

Configure `host-sync.json` in the Plangraph configuration directory with the
absolute `repo` checkout path, the `github_repo` slug, this `host` ID, the
`canary` ID, and the absolute `shared_state` directory mounted on every
host. Set `whoami` and `spawn` to argv arrays for the Keeper identity check
and the spawner health check. For a spawner CLI invocation containing
`spawn --dry-run`, host-sync uses the configured CLI and its global
arguments to route a research card. The route must return an eligible local
leg and runs before Cargo admission. The card supplies the spawner's minimum
positive token estimate because the probe makes no model request. A site-specific
probe wrapper without the `spawn` subcommand still receives its configured `--dry-run`
arguments.
The optional `units` array names tracked
user service or timer files to publish. The optional `with_keeper_backup`
flag includes the Keeper backup binary. Set PATH and the pinned Cargo target
in `host-sync.env` for the local build fallback.

On the controller, set the optional `build_host` object to the absolute
`state_dir` and `bin_dir` of a compatible build host, available locally
through a trusted mount. Point `state_dir` at the host's Plangraph state
directory and `bin_dir` at its installed release binaries. The build host
runs `host-sync --install-release` for the candidate SHA and the same
Keeper backup profile before the controller cycle. The controller reads the
producer's receipt under its shared release lock and verifies the exact
activated SHA, release inputs and executable checksums. An absent or older
receipt permits a local build. An unreadable source or corrupt matching
release stops the cycle. The controller copies binaries from a matching receipt.

Only the exact main tip with green required checks can roll out. The canary
publishes a shared receipt after health passes. Each failed binary, Keeper
whoami, or dry-run spawn probe gets one retry after a short pause. The installed
`pg-spawnd` runs a read-only state-directory probe within the command timeout.
Host-sync compares unit names against the failed units it captured before
activation and counts only newly failed units.

Local activation errors restore the previous files and checkout for retry.
Once a host has a valid good receipt, the first health failure for a release
writes a shared `<sha>.pending` marker and rolls back. The next eligible
cycle tries that head again. Successful activation removes the pending marker.
A second failed health cycle on that head writes `<sha>.bad`, rolls back, and
requests a revert pull request. After an unconfirmed request, a later cycle
checks open and closed pull requests back to the original merge before retrying.
A Keeper schema change holds the release
before activation. The rollout test exercises that hold with an executable Keeper
migration registry. Read each host’s failures with
`plangraph oversight inbox --role attended-impl`.

A failed activation restores the previous checkout and captured artifacts.
Recovery retires a journal with an exact good receipt. When it cannot verify
publication through the recorded path or legacy policy, it restores the prior release.

Each cycle also applies the matching `configuration/hosts/<host>.toml` to
the worker service environment. The profile rollout verifies active service
processes after restarting units with stale values. Profile findings have
their own oversight entry so a healthy binary activation can proceed while
an operator investigates a missing drive or an environment mismatch.

#### Clearing a rollout marker

Run `plangraph host-sync --clear-bad REPO FULL_HEAD --reason "Verified probe recovery"`
using the configured rollout checkout. The command reads the local
`host-sync.json` by default and accepts a config path after the reason. Under the fleet
rollout lock, the command records the reason, host, time, and marker names in a
shared `<sha>.clear-*.json` audit entry and removes the health markers for that
head. The next scheduled cycle can attempt it again. Keeper schema holds and
existing revert requests retain their own records.


The tracked `plangraph-host-sync.timer` runs `plangraph host-sync run`. Replace
the hand-placed service and timer together so all scheduled cycles take the CI
and canary gates. Pending checks, a missing canary receipt, and an occupied
rollout lock defer the cycle. A successful activation clears prior findings.
Before the first controller cycle, run `plangraph host-sync run --dry-run [CONFIG]`.
It reads the exact remote `refs/heads/main` tip and checks prerequisites without
updating the checkout, taking a rollout lock, executing candidate probes, or
writing rollout state. Fetch the candidate commit separately if the preview
reports that the object is missing.
The timer reports a verified cycle as `at <main> installed <release>`. If main
advances during activation, the cycle exits nonzero and reports the newer tip.
The host keeps the healthy activation and its receipt for the revision it installed.

The rollout policy can register additional source checkouts in `checkout_mirrors`,
keyed by the name shown in the timer digest. Each entry needs an absolute `root`
accessible to the host running the timer. For a Windows-native checkout reached
from WSL, use its mounted root and set `git` to the absolute path of Windows
`git.exe`. Other mirrors can omit `git` to use the host's default Git executable.
Each clean `main` mirror advances to the same approved revision when its
`origin/main` agrees. `CHECKOUT` lines report the prior number of commits behind.
A dirty or detached mirror keeps its checkout and reports its distance.
`host-sync --check-release` on the primary checkout reads the local
`host-sync.json` policy and fails if a listed mirror differs from the primary
tracking tip. It reads the existing Git refs without fetching.
The timer looks for other checkouts of the same origin directly under each
mirror's parent and any absolute directories listed in `checkout_search_dirs`.
It logs each unregistered path once using a marker in the host's state.
A mirror failure is reported in the host-sync inbox and retried on the next cycle.
The cycle still attempts every other mirror and retains the primary activation.
The timer verifies the primary checkout's tracking tip after the mirror work
before reporting the whole cycle current.

Host sync reads the candidate's `.claude/settings.json` and deploy manifest
before moving main. It copies the hooks when the verified build-host receipt
covers them all and builds them locally from the pinned candidate otherwise.
It installs them at their manifest paths before advancing the checkout.
`--install-release` also installs the hooks for the supplied checkout, and
`--check-release` checks their executability.
Declare every command hook's destination in the manifest for all roles.
Use a literal executable path or the `sh -c '…; exec "$1" MODE' _ "$HOME/…"`
form in the settings so host sync can resolve the path without executing the hook.

After fast-forwarding the main checkout, run `host-sync --install-release REPO`
with the host's shared `CARGO_TARGET_DIR` in the environment. If activation
fails while refreshing the registry projections, the release install log
includes the [registry field diagnostic](../../docs/fleet-sync.md).
On the first
rollout, build the entry point with
`cargo build --manifest-path REPO/rust/Cargo.toml --release -p plangraph-cli --bin host-sync`.
The manual installer publishes
every binary a workspace crate marks in `[package.metadata.plangraph]`
(`host-binaries`; `optional-host-binaries` for the keeper backup): today
`pg-spawnd`, `pg-disk-hygiene`, `plangraph`, `turn-budget-hook`, `pg-telemetry` and `pg-ctx`,
and a new crate ships by marking itself. It writes them to
`~/.local/bin` and records the installed Rust tree in
`${XDG_STATE_HOME:-$HOME/.local/state}/plangraph/release-built-tree`.
Keep `~/.local/bin` on the landing and pre-push workers' PATH.
The binary install precheck looks for Cargo on PATH and in the host rustup bin
directory. Readback invokes `host-sync --check-release` and requires both a
successful exit and a matching release receipt.

On Linux, initial privileged process reader promotion is an operator step.
From the installed checkout on the landed release, run
`host-sync --promote-process-reader "$PWD"` with the host's authorized sudo
commands available. Later landed installs refresh the privileged reader from
the release receipt. If a privileged staging step fails, the release can
activate with the existing root reader and an oversight finding for the owner.
`host-sync --check-release` includes the privileged reader's protocol readback
in `process_reader_current`.
The controller's `host-sync --release-receipts` verifies the installed release
artifacts concurrently within the fleet deadline.

A release that changes the push gate goes binary first: stage the approved
head in a disposable checkout, run `host-sync --install-release` and then
`host-sync --check-release CHECKOUT HEAD`, and only after that readback
advance the hook checkout. `plangraph landing verify-hosts REPO HEAD` then
checks each roster host's hook bytes, stamped binaries and the `plangraph` its
configured push-worker `PATH` resolves; a failed step keeps the old hook in
service, and a retry starts a fresh attempt on the same release head.

Install matching builds of the worker tools before enabling build mounts. In
the worker service's effective environment, run `pg-spawnd host build-target`
and export the `primary` from its JSON as `CARGO_TARGET_DIR` before invoking
`host-sync --install-release`.

A normal `host-sync` run with a data checkout also copies
`router/ops/fleet-launch-policy.json` to
`${XDG_CONFIG_HOME:-$HOME/.config}/plangraph/fleet-launch-policy.json`, the
copy `pg-spawnd` reads on hosts without that checkout. Run
`host-sync --install-host-policy SOURCE` on a host that has no router data
checkout, after copying the policy to it. A failed install prints
`FAIL host policy: ...`; `pg-spawnd host check-spawn-host` names the same setup
step when no policy is installed.

An authorized release install also writes a JSON receipt alongside the tree
stamp with the build commit and the SHA-256 digest of every published binary.
On Unix, the installer sets executable permissions on the staged file before
replacing the installed binary.
Run `plangraph host-sync --check-release REPO FULL_HEAD` on the target host
to check the pinned checkout and installed files in one read-only invocation. Use
`--with-keeper-backup` for the optional keeper release. The check reads the
receipt under the release lock and requires neither Cargo nor the build cache.
It exits nonzero for a missing or stale receipt, an install in progress, or
different binary bytes. For an older install with only the tree stamp, retry
the authorized installer to build and republish the expected files. For live
evidence, also record the configured unit and run the deployment smoke check.


On disk-hygiene workers, run `plangraph host-sync --install-env disk-hygiene` to create
`~/.config/plangraph/disk-hygiene-service.env` with the checkout at
`~/code/plangraph`, its `.claude/worktrees` directory and
`~/.config/plangraph/pins.json`. The pins producer must publish that file
before the first tick. The disk service still reads an existing
`disk-hygiene.env` and the installer preserves it. The sweep bootstrap
provisions that shared file independently. When both files exist, the
disk service uses `disk-hygiene-service.env` for keys present in both.
The service reads `plangraph.env` first, followed by `host-link.env` and the
disk-specific files. Configure `PLANGRAPH_BUILD_MOUNTS` in the per-worker
`plangraph.env` and give the long-lived worker the same environment.
See [disk admission and build mounts](../../docs/operations/spawner-disk-admission.md)
for filesystem requirements and rollout checks.

On the WSL worker, preview the system install with
`plangraph host-sync --install-wsl-guard POLICY HOST --dry-run`. The plan
lists the unit and environment paths and reports whether the root executable
is ready. From the account that installed the release, an operator runs
`sudo install -o root -g root -m 0755 "$HOME/.local/bin/pg-spawnd" /usr/local/bin/pg-spawnd`,
then runs
`sudo "$HOME/.local/bin/plangraph" host-sync --install-wsl-guard POLICY HOST`. The installer
checks the executable, installs the units and writes the memory floor if its
file is absent. The policy's default floor is 20480 MiB.

After verifying the new system timer, retire the temporary user timer in the
same deploy with `systemctl --user disable --now plangraph-ws-cache-guard.timer`
on the host where it ran. Check `plangraph-disk-clean.timer` for overlapping
cleanup roots before enabling the disk hygiene timer.


On the keeper host, include `--with-keeper-backup` in the release install and
run `host-sync --install-env keeper-backup`. It creates the mode-0600 env file
from the empty connection fields in `keeper-backup.env.example`. The approved
key-placement session supplies the database credentials before the backup
unit is verified or enabled.


On the OmniRoute gateway host, run `host-sync --install-env quota-alarms`.
The installer uses `QUOTA_SNAPSHOT_DB` when supplied, then an explicitly
configured `OMNIROUTE_DATA_DIR`, then the host mount backing `/app/data`
when `QUOTA_GATEWAY_CONTAINER` is set. For an unmanaged local gateway it
looks in `~/.omniroute` and `${XDG_DATA_HOME:-$HOME/.local/share}/omniroute`.
It verifies that `storage.sqlite` can supply quota snapshots and reports the
searched paths on failure. The service opens the selected file read-only.


On the orchestration host, run `host-sync --install-env throughput`. The
installer derives the lander's repository identity from the `origin`
remote of `~/code/plangraph` and sets the project to `plangraph`. The unit
reads the keeper reader's default published snapshot at
`~/.local/share/plangraph/plan.snapshot.json`. The checkout's
`refs/remotes/origin/main`, the lander's SQLite database and the snapshot
must be available before the first throughput tick.

### Keeper deploy smoke

Train deployment uses this same switch for `plangraph-keeper.service`. Set
`PG_KEEPER_DEPLOY_CONFIG` or install `keeper-deploy.json` in the host’s
Plangraph configuration directory. The candidate checkout must match the
train’s landed revision.

Use `plangraph keeper-restart --deploy CONFIG` for a same-schema Keeper and
spawner drop-in switch. The JSON config names absolute `previous_checkout`,
`checkout`, `drop_in`, `candidate_drop_in` and `client` paths, plus the
`spawner_service`, `claim_role`, dedicated `probe_item`, `close_role`,
`close_item` and `decision`. Set `decisions_path` relative to the optional
absolute `decisions_repo`. Otherwise it is read from the candidate’s origin.

After restarting both services, the smoke step claims and releases the probe
item, reads the origin decisions document, and asks Keeper to preview
`close-merged --from-open`. The probes share a 60-second deadline. A failed
step restores the previous drop-in, reloads the manager, and restarts the
previous checkout. A schema change requires the protected migration command.

## Switching a feeder from shadow to live

Scheduled ticks run `plangraph feed --once --dry-run --record-shadow --live-facts` to
record placement decisions. Use the shadow report to review placements and host coverage.
After a healthy readback and rollout approval, add this user service drop-in
to switch the existing timer to live ticks.

```ini
[Service]
ExecStart=
ExecStart=%h/.local/bin/plangraph feed --once --live-facts
```

Run `systemctl --user daemon-reload` to apply the drop-in for the next tick.
The live command honors `feeder.off`. Removing the drop-in and reloading the
user manager restores scheduled shadow decisions.
