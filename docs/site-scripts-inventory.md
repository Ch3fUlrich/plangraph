# Site scripts inventory (2026-12-05)

Owner order: nothing distributed. All logic lives in this repository; site values live in
the one [site configuration file](site-config.md); a script outside the repository is
allowed only when generated or installed from it. This page lists every executable script
found outside the repository on the controller host, excluding checkout copies (directories
with a `.git` entry) and `.bak`/`.retired` copies, with its class:

- **DELETE**: dead (no unit, no skill or brief of the last 10 days calls it) or a duplicate
  of a product command (named).
- **PORT**: logic the product needs; target is a `plangraph` subcommand or crate.
- **CONFIG**: holds only site values; they become keys of the site config file.

Placeholders: `<home>` the operator's home, `<data>` the private router data repository,
`<controller>`, `<build-host>`, `<workstation>` the three hosts. "Used" columns: `unit`
an enabled systemd user unit runs it; `briefs` number of handoff briefs of the last 10 days
naming it; `mtime` last change.

Totals: **DELETE 2379, PORT 41, CONFIG 5** (2425 files; 47 router test files follow their
tool and are not counted). `plangraph doctor site` lists what is still present.

## `<home>/.local/bin` (11 site scripts, 4 links into `<data>` counted there)

| Entry | Purpose | Used | Duplicate of | Class |
|---|---|---|---|---|
| `ci_evidence_only-plan-order.sh` | wait for main CI on a merge sha, rerun once, then post keeper evidence | briefs 1, mtime 11-13 | `plangraph ci-watch --keeper` | DELETE |
| `fleet-tick` | the one 10-minute wait of an orchestrator: queued peer lines + role digest | briefs 4 | - | PORT: digest verb of `plangraph state wait --role` (item LE-ORCHESTRATOR-WOKEN-PER-EVENT-NOT-PER-DIGEST) |
| `fleet-tick-send` | queue one line for a role's next tick | briefs 3 | - | PORT: with `fleet-tick`, beside `plangraph fleet-msg` |
| `pgk-attended-impl.sh`, `pgk-attended-impl-l1.sh`, `pgk-feeder.sh`, `pgk-plan-order.sh`, `pgk-plan-roadmap.sh` | keeper client as one principal: URL + token file + timeout | briefs 19 (plan-order) | - | CONFIG: `[keeper.profiles.<role>]`; logic ported as `plangraph keeper --as ROLE` |
| `plangraph-host-sync` | ff main checkouts, rebuild and install release binaries on a Rust tree change | unit (timer) | fetch/ff = `pg-repo-sync`; install = `plangraph host-sync --install-release` | PORT: remaining tick logic (memory floor, tree stamp) into `plangraph host-sync` |
| `plangraph-main-ff` | ff the main checkout, refuse other branch or tracked changes | unit (timer) | `pg-repo-sync` | DELETE |
| `plangraph-ws-cache-guard` | drop the WSL page cache when Windows is short of memory | unit (timer) | `plangraph host-sync --install-wsl-guard` | DELETE |
| `fleet-name` -> `<data>` | current session name of a role | skills | - | PORT (DATA-NO-CODE-S2-FLEET-TOOLS) |
| `handoff-check` -> `<data>` | validate a handoff card, log Done lines | skills | - | PORT (S2) |
| `resume-digest` -> `<data>` | restart page: identity, card, keeper, operator, spawner, git, inbox, children, carried | skills, briefs 34 | `plangraph resume-digest JOB` (waits only) | PORT: Keeper + Git checks ported as `plangraph resume-digest --role`; Identity, Card, Operator, Spawner, Inbox, Children, Carried open |
| `work-summary` -> `<data>` | 24 h fleet digest | skills | - | PORT (S2) |

Installed from the repository and passing the check when receipted: `plangraph`,
`pg-spawnd`, `pg-disk-hygiene`, `pg-telemetry`, `pg-worktree-sweep`, `flow-watchdog`,
`turn-budget-hook`. Built from the repository but hand-installed without a receipt:
`pg-keeper-backup`, `pg-process-cwds`, `pg-seat-evidence` (add to `host-binaries` or the
keeper receipt). Third-party tools for `site_check.allow`: `age`, `age-keygen`, `agy`,
`antigravity`, `claude`, `gitleaks`, `graphify`, `graphify-mcp`, `herdr`, `lite`,
`litellm`, `litellm-proxy`, `protoc`, `pwsh`, `py.test`, `pytest`, `python`, `shellcheck`,
`temporal`, `uv`, `uvx`, `websockets`. About 40 `.bak` copies: DELETE (counted by the
check as `backup`, not in the totals).

## `<home>/.local/libexec` and unit-run scripts under `<home>/.local/share/plangraph` (7)

| Entry | Purpose | Used | Class |
|---|---|---|---|
| `libexec/pg-idle-alarm.sh` + `pg-idlecheck.py` + `pg-claimcheck.py` | fleet no-progress alarm: no close for 120 min, stale feeder pause, silent claims, failed units | unit (15 min) | PORT: `flow-watchdog` idle checks (HOST-IDLE-CAPACITY-ALARM) |
| `libexec/pg-quota-facts-push.sh` | write the quota snapshot and copy it to feeder hosts | unit | PORT: `plangraph quota` push (FEEDER-QUOTA-PUSH-TIMER) |
| `share/plangraph/spawner-mirror/mirror_spawner_records.py` | mirror terminal spawner records from the build host | unit | PORT: `pg-spawnd` record mirror |
| `share/plangraph/fleet-bus-wake/wake.py` | deliver keeper fleet-bus rows to local sessions | unit | PORT: `plangraph fleet-msg` delivery |
| `share/plangraph/oversight/run.sh` | relaunch the overseer session | timer disabled | DELETE |

Units that run Python from repository worktree copies instead of an installed command
(md-sync and liveness drop-ins point into `plangraph-worktrees/*`): not scripts, but they
break the same rule; their drop-ins move to the installed `plangraph` binary.

## `<data>/router` (52 scripts, 47 tests)

| Script | Lines | Last commit | Class |
|---|---|---|---|
| `bin/ask-guard`, `bin/router-session-start` | 7, 14 | 10-31 | PORT: `pg-hook` hooks |
| `bin/ctx-watchdog` + `ctx-watchdog-watch`, `bin/ctx-cap-check` | 1170+579, 276 | 11-27 | PORT (S3 session lifecycle) |
| `bin/fleet-launch` + `fleet_hosts.py`, `fleet_launch_admission.py`, `fleet_launch_mem.py` | 631+597 | 11-24 | PORT (S3; placement duplicates `pg_worker_core::hosts`) |
| `bin/role_relaunch.py`, `bin/routerctl` | 216, 910 | 11-21 | PORT (S3) |
| `bin/fleet-name`, `bin/handoff-check`, `bin/work-summary`, `bin/go_row_parse.py` | 60, 588, 469, 14 | 11-28 | PORT (S2) |
| `bin/resume-digest` + `resume-digest-carried` | 871, 143 | 11-21 | PORT (S2; Keeper and Git checks done) |
| `bin/operator-ready` | 10 | 10-31 | PORT: keeper operator item state |
| `bin/oom-protect-router`, `ops/oom/install.sh` | 86, 48 | 11-07 | PORT: installer (S4) next to `deploy/earlyoom` |
| `bin/inreview-backfill` | 209 | 11-28 | DELETE: `plangraph reconcile-merged` |
| `bin/sync-memory-graph` | 129 | 10-31 | DELETE: `og-memory` |
| `bin/fleet-poll.py`, `bin/router-poll-nudge.py` | 167, 206 | 11-20 | DELETE: pull mode and nudge unit retired (unit disabled) |
| `bin/inbox-move`, `bin/repoint-launch-specs`, `bin/install-delegation-block`, `bin/recycle-smoke`, `bin/question-count` | 155, 104, 80, 159, 16 | 11-06 | DELETE: one-shot migrations, manual smoke, QUESTIONS.md counter |
| `docs/plan/**` (7), `ops/mcp-shared/**` (3), `repoint/**` (6), `scripts/lift*` (3), `shim/**` (4) | 3.0k | 10-31..11-07 | DELETE: one-shot research, repoint and cutover scripts (S1) |
| `tests/test_*.py` (47) | 14.0k | - | follow their tool: Rust parity tests on port, deleted with a DELETE tool |

Outside `router/`, `<data>` holds 88 more one-shot scripts (`handover/` 62, `research/` 15,
`docs/` 10, `evidence/` 1): DELETE (S1).

## `<home>/.local/share/plangraph/handoffs` (2267 files, 70k lines at depth <= 3)

Per-session kits. Only the attended kit and one plan-order unit script are live; the rest
are one-shot launch, review, merge and row-writing scripts of finished sessions.

| Directory | Files | Newest | Content | Class |
|---|---|---|---|---|
| `replan-briefs-20261102` | 781 | 11-14 | merge, query, status, heartbeat, round and seat launchers | DELETE |
| `router-tools` | 548 | 12-04 | decision-row writers (`go-row`, `pending-row`, `cardpush`), census one-shots | DELETE: rules go to keeper RULE items |
| `plan-order` | 536 | 11-28 | batch launches, review passes; `bin/` review, writer, seat, fast-checks wrappers | DELETE (`plangraph review`, spawner, `plangraph fast-checks`), except `bin/claim-heartbeat.sh` (unit) -> PORT: claim heartbeat of a role (EXEC-OWNER-HEARTBEAT) |
| `plan-roadmap` | 99 | 11-27 | goreq, ticks, watches | DELETE |
| `build-L1-*`, `build-L2-*`, `integrate-*` | 163 | 11-13 | sweep, wait and patch one-shots | DELETE |
| `plan-improve`, `oversight-tools`, `routing-*`, `rules-*.py`, `d5860-*.sh` | 56 | 11-13 | one-shots | DELETE |
| `sol-round2` | 36 | 12-02 | WSL launch and pull scripts of one fix round (13.9k lines) | DELETE: `plangraph host-run` + spawner |
| `attended-impl` | 48 | 12-05 | the attended session's kits, below | 11 PORT, 37 DELETE |

`attended-impl` in detail:

| Script | Purpose | Class |
|---|---|---|
| `kit-20261204/ws-test.sh` | run commands on the workstation from a checkout's HEAD (bundle, scratch worktree) | PORT, done: `plangraph host-run` |
| `kit-20261204/batch-check.sh` | tests, clippy and fmt of the crates and Python tests a fix changes, via ws-test | `plangraph land-train check` for the base-pinned train check, and `plangraph host-run` with the `fast-checks` selector for affected tests |
| `kit-20261204/train-check.sh` | commit gate, file size, scrub and changelog gates of a train tip in a scratch worktree | PORT: pre-push gates of `plangraph land` |
| `rollout/rollout.sh` (1558) | landing runbook as code, journaled 12 steps | PORT: `plangraph land finish` (landing work), steps below |
| `rollout/test-rollout.sh` (1077) | its shell tests | DELETE with rollout.sh (Rust tests replace them) |
| `quarter-tick.sh`, `kit-20261204/{tick,wake,pass}.sh` | quarter-hour beat with the coordinator | PORT: with `fleet-tick` (one beat command) |
| `codex-start.py`, `codex-steer.py`, `kit-20261203c/codex_interrupt.py` | Codex app-server client: start, steer, interrupt a thread | PORT: coordinator client in the spawner |
| `kit-20261204/{auto-pass,code-seat,collect-seats,fix-review,fresh,head_checkout,seat_text,spawn-spec-seats}.py`, `kit-20261203c/{seat_out.py,seats_pass.sh}` | spawn review seats, collect verdicts | DELETE: `plangraph review` + `plangraph_agent_spawn` |
| `kit-20261204/rotate.py` | start a coordinator successor | DELETE: `plangraph_session_relaunch` |
| `kit-20261204/reap-runs.sh` | remove clean worktrees of old runs | DELETE on rollout: scheduled `pg-disk-hygiene` |
| `kit-20261203c/{ws-batch-start,ws-runs}.sh`, `ci-fails.sh` | start or list spawner runs on the workstation; failed CI lines | DELETE: spawner `--host`, `ps --all-hosts`; `plangraph ci-watch` |
| `kit-20261204/resume7.sh`, `kit-20261203c/{run-step,retrailer}.sh`, `{batch_prio,p9_uncovered,mk_lesson_items}.py`, `dup-tools/*` (15) | rollout resumes, one-shot reports and duplicate scans | DELETE |

### rollout.sh steps (PORT targets for `plangraph land finish`)

1. hold-timers: per host record active timers, stop host-sync (and main-ff), wait idle,
   record head, failed units, feeder reason.
2. backups: verified keeper dump; backups of binaries, host-sync script and stamps on all
   hosts with a sha256 manifest.
3. verify-merge: origin/main equals the merged sha (or has it on its first-parent line).
4. fix-host-sync: pin each host's cargo target dir; feeder env file on the build host.
5. install-controller, 6. install-build-host, 7. install-workstation: clone the merged sha,
   build and install binaries as a tracked job, read back the receipt.
8. migrate-schema: keeper schema migration with the migration role, read back version and
   constraints.
9. tree-and-keeper: ff the live tree to the merged sha, restart the keeper, read back
   health and claims.
10. sync-other-hosts: ff build host and workstation, one host-sync each.
11. host-sync-controller: one host-sync (expect `RELEASE SAME`).
12. release-timers: start exactly the timers active at step 1.
Cross-cutting: journal with order enforcement, rollback per step, unknown-outcome exit
(75), dry run by default, never print a secret.

## Site configuration files today

Besides the new `site.toml`, site values sit in: `hosts.json` (host registry, kept and
referenced by `paths.hosts`), `ps-hosts.json`, `overflow-hosts.json`, `plangraph.env`,
`site.env`, `ci-runners.toml`, `feeder.env`, `watchdog.env`, `liveness/*.toml`,
`scrub-words.txt` and the token, key and DSN files. Folding `ps-hosts.json`,
`overflow-hosts.json`, `site.env` and the env files into `site.toml` is open; token, key and
DSN files stay separate files named by path.
