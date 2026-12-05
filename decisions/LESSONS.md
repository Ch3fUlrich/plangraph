# Lessons learned (router)

## Router lessons 2026-11-07 (routing-0332)
- A GO-REQ naming only its latest delta seats can hide unseated commits: list PR commits with files against seats. #572 and #593 both had a gap; replan now states chains as ranges. (D-4613, D-4619)

## Router lessons 2026-11-01 (<host>69)
- L-R4 Never tell an L1 to post as another principal (reviewer token); verdicts only via tools/seat_verdict.py main(). (D-3550, D-3551)
- L-R5 Orders touching secrets or harness config (~/.claude.json, Semaphore secret templates) are refused when relayed; file them as keeper operator_task with exact steps instead. (D-3559, D-3560)
- L-R6 Check PR draft state before handing the operator a merge command. (D-3557)
- L-R7 Commit trailers must be the LAST paragraph; a separate Co-Authored-By paragraph after them hides them from git. [code: trailer check on %(trailers:only)] (D-3545)

## Router lessons 2026-11-01 (<host>61)
- L-R1 Router reads keeper state only via the live API; ~/.local/share/plangraph/keeper.db is a stale copy and gave a cancelled NEXT item. [code: routerctl/heartbeat refuse keeper.db] (D-3524)
- L-R2 Evidence-only items (no code) cannot get a mimo inline seat (no diff_ref); create them with review_tier none + evidence_kinds [decision]. [code: SEAT-VERDICT-INLINE-RUNS prompt-only seat] (D-3525, D-3527)
- L-R3 Cross-repo evidence (plangraph item, AutoOS commit) never verifies under track None; register a track repo. [code: keeper track plangraph/AUTOOS] (D-3512, D-3513)

## Fake rate-limit block 2026-10-24 (operator D-2576: must never happen again)
- L17 State cards and launch prompts carry no availability claims; spawner live state is the only source. (D-2576)

## Fleet orchestration lessons 2026-10-23 (operator D-2473: agents read these; [code] = to become a spawner/keeper/brief check, lane plangraph:LESSONS-TO-ALGORITHM)
- L2 Operator commands must be copy-paste ready: real paths, no <placeholders>. (18:19Z, D-2473)
- L6 Consolidate all findings of all seats into ONE writer brief with same-pattern sweep; re-review delta. (D-2458, D-2472)
- L7 A writer's partial-suite failure is not a verdict: rerun the failing subset on merged head before acting. (#139)
- L10 Verify repo visibility and public state before planning publication steps. (D-2471)
- L12 bash_guard denies unquoted heredocs with $(...): build prompts using python scripts. (D-2473)
- L13 Check review tier before selecting seats: a standard item needs 1 non-Claude seat, no 2nd seat hunt. (STACKDEPLOY, 18:3xZ)
- L14 Open keeper items close via decisions-log `Closes: <key>` without trailing period, not close_on_decision. (D-2462)

## Privacy classes
- 2026-10-03-T3a Review seats must verify production code does not special-case tests or weaken test assertions. (2026-10-03 ~01:30Z)

## Session and handoff mechanics
- D-716 Long-lived context costs dominate model choice: recycle sessions at checkpoints and use quiet heartbeats. (D-716, D-717)
- D-324 Double-quoted launch prompts must not contain backticks; use plain text or single quotes inside. (D-324)
- 2026-10-01-contracts Task contracts must count tool calls exactly (reads, edits, test, commit) <= call cap, otherwise split. (2026-10-01, SYNC-C2)
- D-242 Credential file verification must check non-zero file size (`stat -c %s`), never file content. (D-242, OS-41)
- D-031 Open AskUserQuestion calls block session turns and heartbeats: ask questions only when operator is active. (D-031)
- D-080 Recovery after OOM is far costlier than planned handoff: enforce strict context thresholds. (D-080)
- D-166 Interrupt turns ending with no tool calls and no fin signal; send ONE short wake naming single action. (D-166)

## Permissions and the classifier
- D-194 Agents never read, move, or store credentials; credential placement stays strictly with the operator. (D-194, D-201)
- OS-14 A classifier-refused action is never relayed: the operator must type approval directly in the acting session. (OS-14, OS-15, OS-16)
- D-088 Relayed policy changes trigger instruction poisoning classifier blocks; route policy changes to operator directly. (D-088, OS-16)
- OS-18 Remote host policy changes must be typed by operator in that remote session; supply the exact command line. (OS-18)
- D-130 Never retry a classifier refusal; retrying triggers cascade refusals on unrelated commands. Stop and escalate. (D-130)
- D-134 Orchestrators must never push directly to main: route changes as a lane branch with cross-family review. (D-134)

## CI / pull requests
- D-154-fork Upstream fork PRs require approval before CI runs: execute workflows on fork first and link runs in PR. (D-154)
- D-154-local Never push lanes before local CI-equivalent tests pass cleanly. (D-154)

## Verification
- 2026-10-01-claims Agent completion claims are not evidence: inspect git status, CI runs, or telemetry read-only before reporting. (2026-10-01)
- D-086 Git-ignored local state differs between checkouts; verify operational facts on the main repository checkout. (D-086)
- D-064 Public benchmark cost numbers only shortlist models; evaluate model adoption by actual cost per merged change. (D-064)
- D-175 Probe every model leg with a completion before setting it as a default; never pin untested endpoints. (D-175)

## Fleet operations
- D-198 Web research requires web-capable legs: every external factual claim must cite 2-3 fetched URLs. (D-198)
- 2026-09-28-override Orchestrator overrides of cross-family review NOT READY require written justification and audit sampling. (2026-09-28)
- D-099 Auto-compaction summaries can hallucinate events: security incident claims must cite pre-compaction transcript lines. (D-099)
- D-078 Unbounded dependency installations kill hosts: run builds consuming >2 GB under systemd `MemoryMax=2G`. (D-078, D-081)
- D-171 Unreaped child processes cause PID exhaustion and abort runtime threads: run containers with `init: true`. (D-171, D-174)
- 2026-10-01-zsh-split `zsh` does not word-split `$VAR` expansions; use `bash -c` when looping over variable names. (2026-10-01)

## Windows / workstation
- D-225 Inspect sandbox filesystem contents for plaintext secrets and sparse-checkout leaks, not just push remote URLs. (D-225)
- D-221 Verify CI/deploy scheduler configurations; never assume merging to main triggers automated deployment. (D-221)
- D-344 Local verification counts only when replicating remote CI conditions; inspect CI job steps before accepting green claims. (D-344)
- D-349 Secret access must go through dedicated wrappers that emit only names, lengths, or hashes, never raw values. (D-349)
- D-356 Review questions about files outside the diff are invalid: seat prompts must supply all referenced context files. (D-356)
- D-206 Cross-family review independence: inspect all commit writers on a branch before picking review seat families. (D-206)
- D-561 Pre-push confirming test runs must cover all CI matrix shards including portability linters. (D-561, WIN-PROMPT)
- 2026-10-04-taskkill Never kill processes by executable or image name; terminate only by recorded PID. (2026-10-04)
- D-586 Check blocked high-priority items at every digest for unworked upstream dependency chains. (D-586)
- D-594 When fixing a systemic bug pattern, grep all repository call sites and add negative regression tests. (D-594)
- D-631 Automated session restart loops must enforce launch budgets and halt immediately when freeze is ordered. (D-631)
- D-636 Pipelines must not swallow per-item errors: count errors, trip circuit breakers, and test live function. (D-636)
- D-703 Agent CLIs must only execute inside isolated sandboxes via the approved spawner; guard in bash_guard. (D-703)
- D-748 Security and guard changes require at least one non-Claude review seat specifically tasked with attacking the guard. (D-748)
- D-762 Never write literal pipe `|` inside markdown table cells; spell out or escape with `\|` to avoid shifting columns. (D-762)
- D-776 QUESTIONS.md row ids must use prefix `OS-<n>` or `Q-<NAME>` or sync-md-import silently drops them. (D-776)
- D-805 Resolve git conflicts in separate worktrees; running checkout trees only fast-forward and assert clean status before restart. (D-805)
- D-828 Test safety gate implementations with dangerous actions dry-run/stubbed; verify checksum of target files before running. (D-828)
- D-852 Tests of safety tools must be hermetic with stubbed system binaries (docker/curl/systemctl); fail if real binary reachable. (D-852)
- D-876 List active sessions via `claude agents --json`, never `claude --bg ls` (which launches a session named 'ls'). (D-876)
- D-892 Decisions table rows require five columns and `Closes: key@sha`; verify closure in keeper read-only after sync. (D-892)
- D-908 Concurrent pytest executions across worktrees corrupt shared .venv environments: run one suite at a time per venv. (D-908)
- D-919 Classifier denials on secret-store/DB reads are final; plans must never attempt alternate credentials to bypass. (D-919, D-920)
- D-949 Write tools must read back and verify state changes before reporting success; test with non-persisting mocks. (D-949)
- D-1014 `Closes: key@sha` only matches commits on the item's own repo; omit sha for decision-only closes. (D-1014)
- 2026-10-10-claimed-close Items closing via router D-row must be released first; md-sync skips claimed items; commit trailers do not close. (2026-10-10)
- D-1078 Container deployment scripts must be tested against fixtures captured from real target container images/tools. (D-1078)
- 2026-10-11-atomic-write Write ANSWERS.md and QUESTIONS.md atomically (temp file + mv) to avoid sha256 mismatch halts in md-sync. (2026-10-11, PL-37)
- 2026-10-11-git-env-leak Scrub GIT_DIR, GIT_WORK_TREE, GIT_INDEX_FILE before child git commands/tests to avoid corrupting root repo. (2026-10-11)
- D-1141 Review seats on private lanes must be tool-less by construction (direct gateway API call or print mode). (D-1141)
- 2026-10-12-parent-head Never move parent worktree HEAD while a sandboxed child run executes; test playbooks with evaluation. (2026-10-12)
- D-1170 Watchdog and auto-restart loops must have circuit breakers (backoff and limit consecutive failures); handoff sweeps units. (D-1170)

## 2026-10-13 (<router-session> gen-15)
- D-1232 Semaphore and server cron expressions run in UTC: always specify explicit UTC times in dispatch packets. (D-1232)
- D-1295 Enforce code generation limits in guard/spawner tooling: block orchestrators from writing large code directly. (D-1295)
- D-1347 `claude --bg --mcp-config` resolves relative paths against session cwd: always use absolute config paths. (D-1347)
- D-1356 When documentation/skills contradict DECISIONS, DECISIONS prevails; correct the skill document immediately. (D-1356)
- D-1369 Keeper strictly refuses cancelled dependencies: create and link items in one batch; prune cancelled deps in same edit. (D-1369)
- D-1384 Keeper `show --json` omits dependencies: read text output before modifying depends_on to prevent dropping edges. (D-1384, D-1388)
- D-1402 Commit evidence alone never satisfies items requiring commit+ci; ensure CI run references are attached. (D-1402, D-1403)

## 2026-10-16 (gen-22)
- D-1554 Local brief instructions override general launch prompts: include tool-less restrictions explicitly in worker briefs. (D-1554)
- D-1633 Keeper items of kind question/decision close only via `POST /v1/answer`; D-row Closes lines do not close them. (D-1633)
- D-1713 Verify Writer trailers on every commit in MERGE-READY proposals, not just the seats used. (D-1713)
- D-1747 `close_on_decision` requires in_review state and `batch_ref=<path>@sha256`; open gates close via D-row Closes. (D-1747)

## 2026-10-17 gen-26
- D-1765 Graph restructure batches must evaluate against live graph snapshots; full-list depends_on overwrites drop newly created items. (D-1765)
- D-1781 Public repositories must never contain internal hostnames: store site specific endpoints in uncommitted host env files. (D-1781)
- D-1810 Secret filters must redact sensitive values in-place rather than dropping entire lines (`grep -v`), which corrupts diffs. (D-1810)
- D-1885 Merge chains require passing full test suites before push; re-run specifically failing tests after fix commits. (D-1885)
- D-1899 Writer family attribution derives from harness run records, never from the model's self-generated commit trailer. (D-1899)
- D-1964 Keeper rejects commit evidence predating item claim: always claim the keeper item BEFORE opening the code PR. (D-1964)
- D-2161 Validate keeper batch rules locally before submission: review_tier none requires evidence_kinds [decision]; descriptions <= 2000 chars. (D-2161)
- D-2176-sed Environment sanitizers using sed can fail to strip tokens: print variable NAMES only (`grep -o '^[A-Z_]*='`). (D-2176)
- D-2167 Batch dependency updates must apply as live-unions against current graph state rather than full replace arrays. (D-2167)
- D-2165 Keeper review principals are single-family and project-scoped; verdicts require principals matching target project. (D-2165, D-2178)
- D-2249 `close_on_decision` applies only to review_tier none; standard/high requires commit+ci with Plan-Item trailer and seat verdict. (D-2249)
- D-2293 `zsh` interprets `$VAR:t` as a modifier: quote parameter expansions as `"${VAR}:suffix"`. (D-2293)
- D-2315 ENOSPC disk exhaustion halts all active agents: maintain disk floor alarms and prune terminal-state workspaces. (D-2315)
- D-2324 Review seat prompts touching tests must include test bodies: verify `grep -c 'def test' <prompt>` before launch. (D-2324, D-2331)
- 2026-10-23-fleet-launch Avoid passing command substitutions $(...) in launch flags; write prompt files and supply via file arguments. (2026-10-23)
- D-2372 Execute `date -u` within the exact command generating decision rows to ensure accurate, non-guessed timestamps. (D-2372)
- D-2402 Keeper updated_at timestamps advance on lease renewals: rely on active worker IDs and done_at to evaluate progress. (D-2402)
- L19 Spawners must verify local checkout freshness against origin/main and fail closed to prevent running obsolete rules. (2026-10-24)
- L19 md-sync closes code items only with `Closes: key@sha`; bare keys without sha leave code items in_review. (D-2605)
- L20 Wait loops checking `pgrep -f` match their own command line: wait on worker PID (`kill -0`) or exit files. (D-2607)
- L22 Review seats must pass explicit `--model` flags and record served model identities; family derives from served model. (D-2652)
- L24 Headless agent runners auto-deny tool calls: tool-less review seats must execute via prompt-only API/CLI modes. (D-2688)
- L25 Stop sessions by 8-hex short id from `claude agents --json`; full session UUIDs return 'No job matching'. (D-2690)
- L26 Path-based test selection misses config dependencies: run full test suites when editing configuration or templates. (D-2726)
- D-2774 D-row Closes lists must contain only review_tier none items; including standard/high keys halts md-sync fleet-wide. (D-2774)
- D-2820 Never assign flash/weak models as writers on code fix slices; verify leg model tier before setting fallback writers. (D-2820)
- D-2825 Keeper rejects add_dep on in_review items: link items into the goal path upon creation; note review links in description. (D-2825, D-2805)
- D-2843 Tailor writer stall detection to leg streaming latency: track provider stream bytes rather than flat CPU usage. (D-2843)
- D-2997 Mark provider legs down only upon receiving authenticated provider error payloads from valid requests. (D-2997, D-2999)
- D-2885 Writers must never author Test-Removal or Gate-Edit trailers: ci-gate must validate trailer D-IDs against decisions log. (D-2885, #220)
- D-3009 Execute keeper batch writes against correct port and token; every new item requires a goal edge into an active phase. (D-3009)
- D-3055 Specify review_tier explicitly in keeper item creation batches to prevent defaulting to high tier on standard tasks. (D-3055)
- D-3061 Keeper evidence for commit+ci must use reference format `{commit: <full sha>, ci_run: <id>}` (not key 'sha'). (D-3061)

## 2026-10-29
- D-3114 Assert `[ -c /dev/null ]` during health checks; core system devices must never be targets of rm/mv/sed operations. (D-3114)
- D-3134 Tool-less model legs require complete diffs and test output embedded directly in the prompt text. (D-3134)

## 2026-10-30
- D-3100 Router crons are session-only; on every resume/clear: CronList first, recreate timers, then ping idle orchestrators. (D-3100)
- D-3221 Commit trailers must reside strictly in the final paragraph block; intermediate Plan-Item lines are ignored by git. (D-3221)

## 2026-10-30 (gen-57)
- D-3263 Orchestrator instructions must mandate reporting via message tools: inspect transcripts directly when sessions fall silent. (D-3263)

## 2026-10-31
- 2026-10-31-ci-gate-trailers Trailers concatenated with commit body text are invalid; test renames count as test removals. (2026-10-31)
- 2026-10-31-git-push-origin Worktree defaults push to 'control': always specify explicit remote `git push origin <branch>`. (2026-10-31)

## 2026-10-31 gen-60
- D-3346 Client batch validation only checks syntax: ensure batches satisfy server-side keeper schema rules. (D-3346)

## Restored after S08 seat review (qwen r1: rule-bearing lessons the first prune dropped; verbatim lifts)
- L1 An operator step is a keeper item (waits_on_operator) + gate edge, never only a card line. (code: plangraph:LESSONS-TO-ALGORITHM, done)
- An aborted prompt POST may still have landed: verify delivery in the session's messages before resending, or the session gets duplicate orders (D-165).
- A desired-state sync that cannot express "inactive" silently undoes an operator's UI toggle (OWUI nightly re-enabled gemini, D-1248): every desired-state tool needs an explicit off/active field before it runs unattended.
- A held-file check with a missing tool (fuser absent on <media-host>) returns silence that looks like "no holder" (D-1251): check the tool exists before trusting an empty result.
- 2026-10-17 (D-1607): seat prompts that state the lane's own premise as fact ('fail-closed') get rubber-stamped; seat prompts must ask the seat to verify the premise against source, not assert it.
- 2026-10-26 (D-2948): a qodercli qwen seat on workst answered from another project's context ('revising_website') -> qodercli session/memory is not isolated per run. Until fixed: no qwen seats on user-data repos (privacy 4.6), and every qodercli run needs a fresh HOME/config + a context check in the seat output. [code]
- 2026-10-22 (D-2234): a plangraph "live tree" is the running keeper's code (cwd + PYTHONPATH), so fast-forwarding it = a keeper deploy. Run tools from a separate checkout. And: an environ dump leaked a DSN password into a transcript; grep variable names only.
- 2026-10-26 D-3092: 'script --help' ran a real vault-filing batch (argv other than 'plan' = run); read a script's source for usage, never call it with guessed flags.
- Lease lapse (D-3283): an L1 waiter whose timeout exceeds the keeper lease margin lets leases expire mid-wait; waiter timeout < lease margin, heartbeat before each long wait.

- 2026-11-01 (D-3439): after a hand-started router, fleet_inject resolves the session by launch-record session_id; a null session_id silently stops inbox injection (18 unread for 3 h). Pane moves must rewrite it (merged in LE-PANE-MOVE-EXIT-CONFIRM, PR #7).
- 2026-11-01 (D-3445): SSH forced commands pointing into a .claude/worktrees path break when cleanup removes the worktree (snapshot_serve). Forced commands need a stable path.
- 2026-11-01 (D-3447): review_tier high items cannot be closed by a router decision; an override deadline for them must say "submit for judge", not "close".

## 2026-11-01 <host>56
- L1 ctx-watchdog relaunches an L1 with the launch record's prompt_file; a stale prompt gives the successor an old work order (build-L1-0057 gen-57 vs card gen-60, D-3480). Refresh prompt_file at every recycle.
- L0 A default "another agent supplies what a denied command would return" is permission laundering (D-3472).

## 2026-11-01 gen-70 (<host>59)
- D-3493: a healthcheck can call a binary absent from the image; stack never passed its gate since creation. Check `command -v` inside the image before trusting a dryrun "Healthy".
- D-3498: spawner inline review runs leave no review.txt/evidence.json, so seat_verdict cannot post them -> HIGH closes need waivers (item SEAT-VERDICT-INLINE-RUNS).
- D-3504/D-3505: router hypothesis "stale MCP processes" was wrong; the L1's CLI repro on fresh HEAD settled it. Verify which code path ran before blaming staleness.
- D-3503: `claude stop` on a done session leaves state.json done; any reaper must record its own stops.

## 2026-11-01 gen-72 (<host>65)
- D-3542: seat_verdict.py parses 'VERDICT: REQUEST_CHANGES' as unparseable (first word 'request'); pin the verdict vocabulary in seat prompts or map request_changes -> fix in the parser (mechanical: build-L1 lane).
- D-3543 (repeat D-3408): L2 lane commits landed with only Co-Authored-By and no Writer/Plan-Item trailer; the brief rule alone does not hold. Candidate for code: a pre-push/CI trailer check on lane branches.
- D-3532/D-3542: keeper close_on_decision needs tier none + evidence_kinds [decision] + state claimed/in_review; legacy_state works only from open; edits are refused on in_review items. Plan batches as per-op when they touch items in review.
- D-3536: a router `gh pr merge` can be refused by the auto-mode classifier; it becomes an OS step for the operator, never a workaround.

- 2026-11-01 D-3574/D-3575: before ruling a seat-2 waiver, run plangraph_agent_route for the waiver family; the spawner had no Haiku leg and the real second family (workstation Go qwen3.8-max) was untried.
- 2026-11-01 D-3581: a watchdog recycle renames an L1 (build-L1-0072 -> 0074); orders sent to the old name bounce or are lost: ListAgents before every L1 send, resend open orders after a recycle.
- 2026-11-02 D-3627: handoffs written as deltas of the current thread silently drop open operator tasks kept outside the keeper (<private-repo-b> lost tasks 2-4 over four checkpoints). Operator tasks -> keeper items at once; the handoff gate checks the card against open items.
- 2026-11-02 D-3644: a corpus `--rerun-stage` without `--from-key` picked the source partition by key string (old 09-22 key beat the 10-11 one) and stamped 1,436 recordings with stale verdicts. Every re-run names its source key; a selector that ranks by key string is a bug.
- 2026-11-02 D-3659: rule 3.16 (Haiku seat first) shipped before the spawner had a Haiku leg; an L1 blocked within 1 h. A seat-order rule needs the leg to exist first: check the spawner route before logging such a rule.

- 2026-11-03 (plangraph-replan-0130, D-3703 follow): review legs without tool events (qodercli qwen, inline mimo/luna) emit no progress signal before their answer; an external no-progress guard at 15/15 min cancelled a healthy seat (#352, run-3e452083) after 25 min. SPAWNER-LIVENESS-D3622 must key the idle rule on leg tool_mode/harness and use limits >= the card max_min for these legs. Mechanical: candidate for code (D-103).
- 2026-11-03 (replan-0130, run 41554435952 on #349): tests/test_spawner_git_config_guard.py is flaky in CI (4 tests status failed instead of completed, "host_probe_error: FileNotFoundError"); green on rerun; same test as the 3ab5d3c16 red. Owner build-L1 (fix or quarantine with a leaf).
- 2026-11-03 (plangraph-replan-0130): GitHub ignores .gitattributes `CHANGELOG.md merge=union`, so after any merge every open lane touching CHANGELOG shows CONFLICTING on GitHub while the local merge is clean: one extra local merge + push + full CI per lane (#349, #351, #352 in one day). Fix candidates: CHANGELOG fragment dir (one file per PR) or a merge queue. Owner build-L1 (leaf wanted); mechanical, candidate for code (D-103).

- 2026-11-03 (replan-0132): `gh pr edit` fails (Projects-classic GraphQL deprecation): edit PR body/base with `gh api -X PATCH repos/<owner>/plangraph/pulls/N -F body=@file` / `-f base=main` (#357, 03:35Z).
- 2026-11-03 (replan-0132): a PR CONFLICTING with main shows "no checks reported" and never starts CI: check `mergeable` before `gh pr checks --watch` (#355, 03:12Z).
- 2026-11-03 (replan-0132): Sol overshoots design size estimates 1.3-1.7x (RL3 ~325 -> 422, R6a-2e ~310 -> 528 non-test; run-71ec55ec, run-fcc00c39): brief slices at <= ~250 estimated changed lines.
- 2026-11-03 (replan-0134): serde_json re-parse drifts f64 by 1 ULP: answer from the saved Map.
- 2026-11-03 (replan-0134): the Hand-Edit gate (50 lines) counts CHANGELOG and rustfmt growth.
- 2026-11-03 (replan-0134): a mimo inline seat can die on its output limit with a 12 KB spec + 360-line diff: add "keep reasoning short".
- 2026-11-03 (replan-0134): GitHub shows CONFLICTING after main moves even when a local merge is clean: merge locally and push.
- 2026-11-03 (replan-0134): writer briefs must name the 400-line file cap and tools/check_file_size.py.
- 2026-11-03 (replan-0140): spawner-route implement ranks mimo-v2.6-pro > mimo-v2.6-flash > cx-gpt-6.1-sol, so 2 writer runs went to mimo (the seat family); pin the writer with `--leg cx-gpt-6.1-sol --override-reason` whenever a seat family must stay free (code candidate: route role-aware family exclusion). The default review route also picked a 429 free leg (mimo seat failed; re-spawn with --leg mimo-v2.6-pro).
- 2026-11-03 (replan-0143): a writer brief's edit allowlist must include the file of every type/function its ruling names (Sol run-15f91211 stopped uncommitted).
- 2026-11-03 (autoos-0143): recycled L1 predecessors stay alive as background sessions (job state done, process alive): the successor must claude stop them after ALIVE (rule 2.13).
- 2026-11-03 (autoos-0143): verify the target's current HEAD before granting a ff GO; a reported stale sha (41e7b729) was wrong, the checkout was at 4c207435 incl. #336.

- D-3753 (15) A fix-round ruling must keep every probe its finding names (RL5b r1 cost r2).
- D-3753 (16) Keeper wrapper and helpers live in the durable B dir, not job tmp (they died with each session).
- D-3753 (18) Probe operator steps from the operator's host with a dummy payload before sending (wrong host `code` cost 3 attempts and 2 days).
- D-3753 (19) After opening a PR, check mergeable and a real check run before writing "CI running" (#381 sat CONFLICTING 50 h).
- D-3753 (20) A stdio MCP server never answers notifications and bounds every reply (plangraph_agent_ps wrote 61 MB, then id-null replies blocked the reconnect).

- D-3754 (21) A writer's run ends with its final message, so briefs say never end the turn while a command runs, and queues check for a new commit (NO-COMMIT).

- D-3755 (24) Prove MCP attach with a real stdio handshake, never an in-process import.
- D-3755 (25) A wrapper that prints a failing code must exit with it (tools\seat.ps1, owner <private-repo-b>).

- D-3760 (32) A report to a session on another host must be readable from that host (a host-local jsonl is not; relay the text by SendMessage).

- D-3762 (33) GitHub can report a check in_progress with a conclusion for many minutes; the keeper verifier reads that as pending. Treat a set conclusion as finished (owner evidence_ci).

- D-3793 (replan) [code] Never time-limit a mutation script that edits source in place: SIGTERM skips `finally` and leaves a mutated file; mutate a temp copy (register 44).
- D-3793 (replan) A hand-edit commit over 50 changed lines fails ci-gate and a force-push is off the table, so it costs a new branch and PR: count numstat before the first commit (#391 replaced by #394).
- D-3793 (replan) [code] A no-tools seat cannot see code outside the diff: its MED on doctor.py:159 claimed invented args while the same call was at cli.py:150 (D-3790); give seats the callee signature or treat cross-file claims as needing a probe.
- D-3793 (replan) [code] Host checks must use the run's own config: `opencode models` without --standalone answered from the shared server, so one host refused every leg and another checked nothing (register 47, #394).

- 2026-11-05 D-3875: a router relay of an operator 'allow' for config or permission edits does not count; the executing session refuses it correctly. Send an OS line for that session instead.
- 2026-11-05 D-3866: before a probe GO, search the whole notify path and require a dry-run count on real history; the first tick flooded 1124 lines from old terminal runs.
- 2026-11-05 D-3879: a launch prompt with generation, ids or model goes stale and contradicts the card (3 days old, said Sonnet against D-3863). Prompts name the card only; LE-HANDOFF-CARRYOVER-AUDIT checks it.
- 2026-11-05 D-3882: `claude ps` and `claude status` are prompts to a new model session, not subcommands; 4 calls started 4 one-shot router sessions. Use ListAgents and job state.json.
- 2026-11-05 routing-0191: D-3917..D-3934 rows first carried guessed clock times (22:xx to 0:0x) while real time was 21:5xZ; I wrote them without `date -u` (standing trap). Corrected in the log. Rule: run `date -u` in the same command that writes the row.

- D-4233: a router order must not make a session use another identity's token; the session's refusal was right. D-4229, D-4236: GO-REQs omit changes and cite wrong rows, so read the source hunks before a GO.
- 2026-11-06 D-4490: a GO-REQ with a clean delta seat can hide stale stacked content; compare ancestry with sibling PRs before a GO (#576).
- 2026-11-06 D-4495: digest LAPSED lines are card against routing's holds, not keeper state; read pg show before telling an L1.
- 2026-11-06 D-4508: a GO-REQ seat label can be wrong; read the run record chosen leg before counting families (#552, mimo called deepseek).
- 2026-11-06 D-4510: try the keeper verb before telling an owner an item is unblocked; router role cannot run verdict.
- 2026-11-06 D-4523: a text-matching deny rule does not see a command inside a script; put the check where the action happens (pre-push hook), and read the script when an agent reports a passed rule.
- 2026-11-06 D-4529: a merge condition that fails returns to the router even if the merger checked it another way; write conditions a merger can test.
- 2026-11-07 D-4630: a CI step reading a file from the PR base breaks every open PR whose base predates the file; read a new gate step against old bases, not only against this PR (incident 383).
- 2026-11-07 D-4627: a planned Closes row stays conditional; read the item with its owner before writing it, the token acts on its own at the next md-sync.
- 2026-11-07 D-4621: a dead router must not read as a free merge lane; only the merger merges, with a D-id.
- 2026-11-07 D-4646: read a limit from the live process, not the config: four files said 330000, every live session ran 300000, so compaction beat the handoff by 17k.

- 2026-11-07 D-4749: md-sync reads the main data checkout through ~/code/<router-repo> symlinks; a log-branch merge on origin does not reach the keeper until that checkout is fast-forwarded. Code fix candidate: read origin/main.
- 2026-11-07 D-4757/D-4758: writing a CHANGELOG stamp before running `date -u` produced wrong times twice; run date first, pass it into the writer.
- 2026-11-07 D-4776: a router-dictated fix order (D-4771 "link after update-ref") was wrong and cost a round; state the invariant (no ref may point at missing objects) instead of the step order.
- 2026-11-07 D-4779: a deploy probe listing review legs is the cheapest check against operator model bans; compare it with rule 4.00 on every spawner deploy.
- 2026-11-07 (D-4808, routing-0359): an operator language rule (D-4691) applied unevenly across GOs until the router wrote one line (new module = new code; fixes/glue = existing). Write the interpretation row the first time a rule is applied, not after the third PR.
- 2026-11-07 (D-4812): an L1 started inside a spawner job dies when the job's process tree is reaped; long-lived sessions need their own unit, never an escape from a job.
- 2026-11-08 (D-5003): the router itself serialised an L1's ready lanes ('X after Y'); with 8 ready lanes only 1 spawner run was in flight. Give items as parallel lanes, never as a queue.
- 2026-11-08 (D-4986, D-5002): L1 recycles start two successors 2-3 s apart (self-launch + ctx-watchdog); keep the launch-record session, stop the other, until LAUNCH-SINGLE-GUARD lands.
- 2026-11-08 (D-5000): Windows gh keyring logins are invisible to non-interactive sessions (ssh, agents, scheduled tasks); use --insecure-storage.
- 2026-11-08 (D-5008/D-5011): batching three GOs in one D-row bounced all three merges; the go-row-gate reads one PLAN block per row. One PR per row.
- 2026-11-08 (D-5035/D-5042): a role lock alone did not stop double launches: two ctx-watchdog runs 2 s apart each saw a fresh marker_ts after the lock was released; a per role+handoff quiet window did. Check the ledger (caller, handoff) before blaming a second launcher.
- 2026-11-08 (D-5044): 'waiting for review' was bookkeeping, not models: seats ran, but no code posts a seat result as a keeper verdict and router/l1 roles may not; 173 of 177 in_review items had no verdict. Measure the keeper fields before adding seats.
- 2026-11-08 (D-5040): hosts drift silently without a sync job (<controller-host> spawner 160 commits behind main, <build-host> 608); a deleted worktree broke <build-host> ps. Detection items are not sync.
- 2026-11-08 (D-5050): faults surfaced only when the operator asked: built-but-unwired features (overflow, verdict tool, usage tool) and 26 permanent routerctl noise lines hid the real stale-ready line. Done must mean live (9.13); every status line needs an owner.
- 2026-11-08 (D-5049): ~half of failed CI runs were seconds-long policy checks; the affected-test selector existed but only CI used it. Pre-push preflight in the spawner, not in briefs (3.31).
- 2026-11-08 (D-5059): a PR whose writer and seat ran only the changed-file tests broke 127 other router tests; data PRs get the full suite before GO.
- 2026-11-08 (D-5068): the router asked <server-host> to copy a Vaultwarden secret without an operator D-id; secret reading stays operator-only even when a leg is down.
- 2026-11-08 (D-5056): raising <build-host>'s writer cap 4->6 left ~4 GB free and <build-host> stalled (twice today); admission must count seats against the floor.

- 2026-11-08 (D-5075/D-5079): Claude shells run at oom_score_adj -900 and children inherit it; affected_tests.py -n auto (12 workers x2 writers) OOMed <controller-host> while immune. Gate: OOM-ADJ-INHERIT.
- 2026-11-08 (D-5074/D-5088): replan called <build-host> or delta seats "witnessed" or in scope when record.json said unwitnessed or the findings sat in files outside the PR; always read record.json + findings. Gate: SEAT-VERDICT-TO-KEEPER.
- 2026-11-08 (D-5090): "OpenCode Go down" was the plan quota, not a missing key; check the leg-state evidence before routing a secret move.
- 2026-11-08 (D-5116): claim leases lapse silently: FLOW-WATCHDOG and SEAT-VERDICT-TO-KEEPER fell back to open with lanes open after an L1 recycle and nobody noticed for 4 h. Gate: FLOW-WATCHDOG lapsed-lease check.
- 2026-11-08 (D-5123): the router stopped an operator-attended planning session on a card line "idle -> stop"; only the operator closes attended sessions.
- 2026-11-08 (D-5125/D-5129/D-5136): rulings from an L1's summary went wrong three times (Gameyfin vs D-3831, a close on a test commit, a flipped provenance test); read the rule, the item's done line or the hunk before ruling.
