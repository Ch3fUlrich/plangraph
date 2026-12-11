# Batch

Role: the batch-mode orchestrator and its writers. One strong writer takes several related
cards, starts an independent reviewer on its head and fixes findings in the same session.
The orchestrator combines accepted heads into one batch PR.

R-batch-01: Give one strong writer a package of 5 to 20 related cards with disjoint write sets, in one worktree at the fetched origin default head; it owns code, tests, fixes and the PR end to end.
  Never split related ready items across writers, for any agent type; a batch of one is right only when no related item is ready.
  When one leg is out of quota the batch goes to the next implement leg; single-task (`piecewise`) runs follow the worker card.
  While Codex is not served, Claude Sonnet or Opus write batches, in Claude Code or through agy; no batch waits for a quota reset (routing DECISIONS 3.58 (2), D-6366).
  Launch with the agent-neutral writer driver (today plan-order `bin/writer.sh NAME WORKTREE BRIEF`; the spawner route picks the leg).
  (why: one context per change set avoids per-card handoffs and cold restarts; source: routing DECISIONS 3.56 (1) D-6357, plangraph:BATCH-PORT-WRITER-DRIVER, LE-BATCH-DRIVER-SINGLE-AGENT)
R-batch-02: Every brief names the goal, Plan-Item keys, scope files, checks, commit trailers, round cap and status file ending `<NAME> DONE`.
  (why: fixed fields let the driver check completion; source: briefs-0511/SKILLMODES-1.md, plangraph:BATCH-PORT-WRITER-DRIVER)
R-batch-03: Run fast checks on the exact head before review; require its fast-checks stamp before starting the seat.
  (why: review and CI must not find gate failures first; source: plan-order/bin/fast-checks.sh and review.sh)
R-batch-04: Start an other-family review with repository access on the exact head, fix confirmed HIGH/MED findings and repeat while progress permits.
  Native admission: `rust/pg-spawnd/src/round_progress.rs` records confirmed HIGH+MED per writer round.
  Stop rule (one owner): 3 rounds in a row that bring the count no lower than the best so far refuse the next writer with `no_progress`;
  from round 3 on a count still above half of the round-1 count refuses with `slow_progress`; round 9 always refuses with `round_cap`.
  See `docs/SPAWNER.md` for verdict-file binding and the single narrow fix exception.
  At the cap, close the PR unmerged and have the strongest available planner define slices <=800 changed lines (excluding Cargo.lock and generated files) with all open findings verbatim.
  Exception: one or two confirmed MED findings with clear fixes permit one narrow fix round. A HIGH, three or more MED, or a second miss closes and replans.
  (why: an in-session fix loop avoids relaunch cost; source: routing DECISIONS 3.35, D-5909, D-5927, D-5964)
R-batch-05: Reviews run first on Muse Ember, then SubQ Savant; OpenCode DeepSeek (deepseek-v4.1-flash) substitutes only when SubQ is capped or times out, without waiting.
  The reviewer's family always differs from the writer's (a gemini writer skips argon).
  The reviewer's family differs from every writer family of the diff, so a Claude-written change never gets a Claude seat.
  The writer runs them itself with the agent-neutral review command `plangraph review` (plangraph:REVIEW-CMD) as its REVIEW_CMD;
  it spawns role review with every writer family excluded in a no-remote checkout.
  Credential, auth, access and secrets reviews require witnessed Sonnet high; every seat's family differs from all writers and its verdict names the exact head.
  Scripts and rules name the role, never one agent (review.sh, writer.sh).
  (why: reviews must progress cheaply on limits the writers do not use; source: routing DECISIONS 3.58 (1) D-6366, 3.56 (4) D-6357)
R-batch-06: Use `VERDICT: ACCEPT` or `VERDICT: REQUEST_CHANGES` for writer reviews, naming the full head sha in the review.
  For the batch merge-delta approval, request `HEAD: <full sha>` then `VERDICT: PASS` as its last two non-empty lines, as required by merge_batch land.
  Never translate a reviewer's verdict yourself.
  (why: the driver and merge gate require different verdict formats; source: plangraph:BATCH-PORT-WRITER-DRIVER, tools/merge_batch_land.py::check_approval)
R-batch-07: Admit runs only with at least 5 GB free on `/` on every host; stop running writers at 2 GB free, with no percentage threshold.
  Share one Cargo dependency cache per host; each concurrent run gets its own target for its final binaries.
  The run removes its target at its end; the disk guard deletes idle ones.
  (why: full disks, and shared binaries failed parallel tests; source: D-5946, plangraph:LE-WORKTREE-CARGO-TARGET-FILLS-DISK)
R-batch-08: Place writers through spawner host admission and overflow using free RAM and disk, trying dell first; never use a host-local launcher.
  (why: a local launch left a free host idle; source: routing DECISIONS 7.1, plangraph:LE-PLAN-ORDER-WRITERS-BYPASS-HOST-PLACEMENT)
R-batch-09: Combine heads with accepted keeper-bound spawner reviews and green fast gates using `tools/merge_batch.py build` and `push`.
  Record every part's run id with `review --run-id` before `go-req` and `land`.
  Run one full CI at the batch head and one review of the merge delta (remerge-diff) before `land`.
  Single-PR exceptions require the exact token in the GO row: `EXCEPTION:main-red-fix` (main red, merger's own fix),
  `EXCEPTION:only-one-ready-pr` (one PR ready and no other), or `EXCEPTION:operator-order` (operator order for that PR).
  (why: one CI and one GO replace per-PR gates; source: routing DECISIONS 3.39 D-5938, tools/merge_batch.py)
R-batch-10: Send one GO request per batch naming its PR, full head sha, each part's keeper-bound review run and CI result. Include the rule 3.17 block.
  Its exact format is `PLAN <keeper key> conforms=yes|no deviations=<text|none>`; `conforms=no` requires stated deviations.
  Follow the plain branch and authorized hand-cut procedures in docs/landing-train.md when cutting sources.
  Gate/workflow edits (GATE_PATHS in tools/ci_commit_gate.py) require a router Gate-Edit D-id. (why: routing compares one patch per GO; source: plangraph:BATCH-PORT-GO-REQ, docs/ci-gate.md)
R-batch-11: Record every incident or workaround in the same beat: every session, router included, sends plan-order one line `LESSON <what> <evidence>`.
  plan-order attaches it to an existing LE item or defines a new one, names its writer run and starts the fix.
  (why: unrecorded lessons repeat; one converter keeps one item per root cause; source: routing DECISIONS 2.12 D-5852, 3.56 (2) D-6357)
R-batch-12: After merge, close merged items with GO and review evidence; sweep their branches and clean, idle worktrees using a restore list.
  Preserve dirty trees, unpushed work and live or unit-referenced worktrees.
  (why: stale worktrees waste disk and obscure live work; source: plangraph:MERGED-WORKTREE-BRANCH-SWEEP, LE-CLOSE-MERGED-AFTER-BATCH-MERGE)

R-batch-16: Facts first: the brief carries the measured cause, the done criteria and the files; an unknown cause gets a short research run before the writer, never inside it.
  (why: writers that researched causes themselves spent most of their tokens on it; source: 2026-12-05 Opus package runs, measured briefs)
R-batch-17: One independent review per PR head; the owner fixes every finding in one round; the re-review reads only the fix commits; a rebase with an unchanged patch keeps its review.
  (why: 509 of 1419 reviews were repeats of failed or stale ones; source: plangraph PR #1349, D-7171, plangraph:EVIDENCE-SURVIVES-CLEAN-REBASE)
R-batch-18: The writer finishes the package, has its head reviewed through REVIEW_CMD, fixes the findings,
  then runs the affected tests and lints on a connected host and reports; the report quotes the summary lines. The full suite runs once per train.
  (why: writers without tests and hand-started seats were the slowest steps; source: plangraph:WRITERS-COMPILE-AND-TEST-BEFORE-REPORT, plangraph PR #1356 host-run)
R-batch-19: Route writers and seats by measured success (share of runs ending with a commit and passing tests, per leg), not price; no hand pins, and a pin keeps the route's fallthrough.
  (why: 70% of runs were pinned; pinned writers died silently on a 429; source: plangraph PR #1359, route-shadow report)
R-batch-20: A broken tool is the first priority: it gets an owner in the same pass and the briefs carry the workaround; every run's end reaches the session that spawned it.
  (why: a broken wait and an unread inbox cost 9 hours; source: plangraph PRs #1355, spawner parent-inbox)
R-batch-21: Land on a fixed rhythm: one train when 3 to 5 heads are accepted, or every hour with at least one; waiting trains merge into one.
  The product builds it (`tools/merge_batch.py`, `plangraph wait ci`) and `plangraph land-train finish --apply` closes it in one step.
  Claim a package once at its start; no keeper ceremony in between.
  (why: trains assembled by hand waited hours on finished CI; source: plangraph PR #1355, LANDING-RHYTHM item)

## Port to code

Keys below are in the `plangraph:` namespace. Work-mode ports are dependencies of
plangraph:WORK-MODE-SETTING; R-batch-11 uses the cross-cutting LESSON-TO-GATE item.
Rule 2.12 places incident-specific LE items under LESSONS-ENFORCE. These are implementation targets, not claims that the gates
already ship. When a port lands and enforces the rule, replace its procedure with a code pointer.

| Rules | Keeper item / existing code |
| --- | --- |
| R-batch-01..04, 06 | BATCH-PORT-WRITER-DRIVER (native-codex runs: `rust/pg-spawnd/src/native_writer.rs`), LE-BATCH-DRIVER-SINGLE-AGENT |
| R-batch-05 | REVIEW-CMD, ROUTE-ORDER-D6310, MIMO-BATCH-CAPACITY-D6357 |
| R-batch-07 | LE-WORKTREE-CARGO-TARGET-FILLS-DISK, HOSTS-RUST-S5-DISK-HYGIENE |
| R-batch-08 | LE-PLAN-ORDER-WRITERS-BYPASS-HOST-PLACEMENT |
| R-batch-09 | `tools/merge_batch.py` (existing code), WORK-MODE-S4-CONSUME |
| R-batch-10 | BATCH-PORT-GO-REQ |
| R-batch-11 | LESSON-TO-GATE (cross-cutting) |
| R-batch-12 | MERGED-WORKTREE-BRANCH-SWEEP, LE-CLOSE-MERGED-AFTER-BATCH-MERGE |
| R-batch-16, 17 | EVIDENCE-SURVIVES-CLEAN-REBASE, plangraph PR #1349 (review admission) |
| R-batch-18 | WRITERS-COMPILE-AND-TEST-BEFORE-REPORT, AUTO-REVIEW-ON-WRITER-COMMIT |
| R-batch-19 | ROUTE-BY-MEASURED-SUCCESS, plangraph PR #1359 (pin fallthrough, route-shadow) |
| R-batch-20 | spawner parent-inbox delivery, CI-WAIT-RETURNS-WHEN-CI-ENDS |
| R-batch-21 | LANDING-RHYTHM-TIMER, plangraph PR #1355 (land-train finish) |

R-batch-13: Freeze `land` and `merge-part` while main's latest tests run is not
  completed green on main's tip. Only a GO row naming the exact head and token
  `EXCEPTION:main-red-fix` waives the freeze (`merge_batch land --go-row PATH`);
  the candidate still needs its own full green CI and reviews. Trial runner
  variables on a non-main branch with a full green workflow_dispatch run first,
  and record that run, head and labels in the D-row before switching runners.
  See docs/ci-parallel.md for the procedure; router-owned merge-part is external.
  (why: a red main tip hides each new batch's regressions; source: plangraph:LAND-FREEZE-ON-RED-MAIN, docs/ci-parallel.md)

R-batch-14: Every writer commit fixing or implementing keeper items carries one
  `Plan-Item` trailer per fixed key, even within a larger item. Warn on named keys
  missing from commits with `ci_commit_gate.py check --base BASE --head HEAD
  --item-text PART.txt`; CI reads the PR title/body from the GitHub event.
  Coverage policy: `rust/pg-policy/src/plan_items.rs`, called by `tools/ci_commit_gate.py`.
  (why: parent-only trailers prevent close-merged proof; source: D-6054)
R-batch-15: Before plan-order sends DONE, run `pg close-merged KEY GO-D-ID`
  without `--apply` for every item being reported DONE. Require a proposed transition
  to done. On refusal report the key and exact refusal reason.
  (why: merged fixes need verifiable keeper evidence; source: D-6054)
