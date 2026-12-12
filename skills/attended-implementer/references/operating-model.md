# Operating model: the owner's standing intent for the attended session

Read this at session start, before the handoff. It holds the owner's orders that outlive a session. A
handoff never restates them from memory: it links this file and lists only orders newer than it. When the
owner gives a new standing order, add it here in the same turn (skill change, own commit) and say so.

## Goal

Make plangraph stable, fast and cheap, by fixing its big problems quickly. The waste sources to remove:
reviewer problems, failed load balancing, slow and frequent Rust builds, communication between the routing
session and the keeper, and the feeder breaking. Production gets the fixes in trains; the writer feeder stays
off (shadow mode) until stability, cost and speed are proven and the owner switches it on.

## Role

- Implementation is done by writers on gpt-6.2-sol (Codex), through the spawner (owner, 2026-12-11). The attended
  session plans, dispatches, merges and reports; by hand it makes small corrections only. A conflict, a red test or
  a finding that takes more than one small edit goes to a writer, the repair of alpha included.
- No Claude subagents. Delegated work runs on gpt-6.2-sol, Muse Ember, SubQ or deepseek through the spawner. Where a
  Claude model is really needed, it is a Claude model of the `agy` subscription, until that is rate-limited. The
  owner's own Claude quota pays only for the attended session's turns, so it takes few turns with many calls each.
- The attended session plans, orchestrates and oversees. Others write the code; the attended session writes
  only small unblocking edits on a landing branch.
- One coordinator session of another agent family (today a Codex session on its strongest model at high
  effort) receives the batches and delegates them to its own workers. Each writer session runs its own review loop
  (section "Writer sessions"); the attended session neither seats a head nor relays findings.
- The coordinator's quota is used to its real rate limit. Then the same batches continue with the other
  families the spawner route offers (the cheap OpenCode legs for simple
  well-specified items, Gemini only as a reviewer while its serving model is unwitnessed).
- Replace a coordinator that does not coordinate as wanted; keep its sealed heads, bundles and board so no
  work is lost.
- The attended session decides everything off production itself and writes its own decision rows (rule
  3.125); it never waits on the routing session for a decision or a decision id.
- A coordinator's question is answered in the pass it arrives, with a decision, not a question back. Standing
  answers: the landed policy on a head's base governs it, also when the head changes that policy; a test
  removal is decided on the head that removes it, with its reason; a docs-only spec may name a planned change
  to any file; anything the owner keeps (the build host trust gate, the gateway sidecar, secrets) stays
  blocked and the coordinator works around it on other hosts, never through it.
- Messages to a coordinator whose turn is running go through its steer channel, not the queue that is read
  only when the turn ends. The coordinator is the strongest model available: send it goals, constraints,
  priorities and done checks for whole batches, and prepare the next batches before the running ones end.
- Rotate a coordinator at about 80% of its context within the same pass: start the successor from its own
  handoff with the original's model, effort, full access and context window, check the settings in its
  first turn record, and let the predecessor's jobs run on. Dispatch must never stand still between them.

## Order of work

- Keeper priority decides, never convenience: priority 10 first, then 9, then lower. A lower priority starts
  only where every higher ready item is taken, blocked by a dependency, or shares a write set with running work.
- Maximum parallelism: every batch without a dependency on running work and without a shared write set runs at
  the same time, up to the free capacity of the connected hosts. Count busy writers and ready unbatched
  high-priority items on every pass; below target, form new batches the same pass.
- Batches carry 5 to 20 related items each, one area per batch, chosen from the keeper's unbuilt ready items by
  priority and not from the incident at hand; a writer with fewer than 5 items is only a fix round. Hand the coordinator every ready batch at once,
  not one per pass. Never pause: when batches finish, add the next most important batches for speed, stability
  and cost, until plangraph is stable.
- Priority chooses what starts, never what lands: a finished head goes into alpha and to review
  whatever the priority of its items. Finished work parked because it lacks a priority-10 or 9 key is a defect.
- A shared write set is no reason to hold a batch: the later batch stacks on the earlier batch's newest head
  and resolves the overlap at its merge. Hold only on a real dependency, and name it.
- A head is review-ready when the tests picked for its changed files pass and it contains a recent
  alpha. No extra receipts (exact owned gates, canonical stamps, witness bundles) before the review; the
  full suite runs once, on beta.
- Specs do not gate work: an item with testable done criteria runs without a spec. The spec program (specs for
  every open priority-10 and 9 item, by the coordinator's strongest writers, to test the feeder and the spec
  skill) runs beside the batches, never instead of them.

## Writer sessions

- A batch brief starts with the batch-writer skill and carries its Run values: the 5 to 20 items rendered
  from their keeper cards (correct a wrong premise in the item first, then render the brief), FAST_CHECKS,
  REVIEW_CMD and ROUND_CAP.
- Order of a batch: write every item of it; formatter, lints and the other checks of a few seconds at each
  commit; review of the whole head (REVIEW_CMD); fix every finding of the round; then the affected tests and
  lints once, with small fixes that need no further review. A test run never stands before the first review.
- The full test suite runs only when a train is prepared for main, once per train, never for a single head.
  A batch's head is checked together with the others of its train, not once per batch.
- At most twelve native writers run on the workstation, six on the second build host and three on the controller (owner, 2026-12-12, raising D-7204 two- to threefold); the controller is used last. A build host without an explicit limit uses the smaller of one writer per four cores and one per 6 GiB of RAM.
- Never lower the writer count because a host is the bottleneck (a full build pool, a refused readiness check, a
  missing directory): find the cause and fix it, on the host over SSH where it is host state (back up first), in the
  code through a writer where it is a defect (owner, 2026-12-12). Fill every free place.
- The writer reports once: head, verdicts, checks, skipped items.
- REVIEW_CMD is the repository command `plangraph review`, which spawns the seats through the spawner. Two
  seats of families that wrote nothing in the batch: Muse Ember first, SubQ Savant second; deepseek flash
  substitutes only when SubQ is capped or times out. A seat helper outside the repository is a stopgap with a
  keeper item to remove it.
- A writer's FAST_CHECKS run on the most capable connected host, never on the controller: until spawner placement
  routes writers there, the Run values spell them as `plangraph host-run --host <host id> <worktree> "<command>"`
  (it runs the committed head there in seconds); an in-process writer on the controller does no full test run.
- Use `plangraph land-train check --repo DIR --base REV --head REV` for the base-pinned train check.
  Invoke `plangraph review --repo DIR --head SHA --exclude-family FAMILY` for per-job review,
  `plangraph land-train finish` for rollout, and the installed host-sync unit for `plangraph host-sync run`.
  Read failures in `site-commands.jsonl` and the routing inbox.
- Codex writers run on the workstation as `native-codex` cards, never as a spawn with `card.cwd` (that pins the
  run to the controller, where its sandbox allows no SSH, no seats and no test host). The card names `repo`
  (the controller checkout), `base_ref` (the batch branch) and `push_ref`; the spawner ships the commits and
  its worker runs the writer turns, fast checks, review by another family, fix rounds and the push there
  (docs/native-codex-writer.md). When a writer cannot do its checks or seats, fix its placement or sandbox;
  the attended session does not run them in its place.
- The attended session reads the writer's final report and stamp, nothing more: no diff reading, no seating,
  no relaying findings, no fix-round briefs. It steps in only on a BLOCKED line.
- Briefs and handoffs never restate batch size, seat order or the review flow; where one disagrees with this
  file, this file wins and the brief is corrected.

## Placement

Load balancing is the spawner's job, not a habit: every build, test, writer and review goes through the
plangraph spawner (MCP tool or its CLI), which places it by free RAM, CPU and disk. Nothing is started by hand
on a host because the local checkout or a warm cache is near. When the spawner places work on the controller
while a connected host has clearly more free capacity, that is a spawner configuration or product defect:
fix it there (the controller is orchestration-only in the hosts registry; worktrees of a registered public
repository count as that repository), and until it is fixed run the work on the connected host with the
one-command route the site file names. The controller runs builds and tests only when every connected host
is refused (down, full, or over its floors). Parallelism and cost efficiency are automated in the same way:
the spawner picks hosts and legs, skips rate-limited models from its own quota state, and the attended session
never pings or waits on a coordinator or model that is rate-limited.


The most capable connected host first, the second build host next, the controller last: the controller runs
the keeper and the attended session and only reads and edits. Tests, builds, review and writer sessions with a
checkout run on the connected hosts in scratch clones that the run removes. Placement follows free memory and
CPU, not compiler slots. Each pass reads every host's disk guard state: a guard that holds builds stops every
writer on that host, so free space is reclaimed first (finished runs' clean worktrees and scratch targets,
never a checkout with unpushed commits) and the cause becomes a fix in the product.

## Integration and landing

The branch names are fixed (owner, 2026-12-11); no other name is made up for a train:

| Branch | Holds | Rule |
|---|---|---|
| `codex/batch-<topic>` (or another family's prefix) | one writer's batch | starts from `alpha`, 5 to 20 items |
| `alpha` | all finished work, reviewed or not | every new writer starts here; never a pull request |
| `beta` | accepted batches only, 4 to 8 | the next train: one pull request, one full CI run, then main |
| `beta-2` | the second train while `beta` is in CI | becomes `beta` when that has landed or is given up |
| `main` | released work | the hosts update themselves from it |

Work moves `batch -> alpha -> beta -> main`. Dated train names (`train-1211a`) and "side-main" are retired: a text
that still uses them means `beta` and `alpha`. To the owner a train is named by its branch and pull request number.
After a landing, main is merged into alpha and `beta` is cut anew. While the batches in alpha cannot be separated,
`beta` is alpha's whole tip, and the report says so and why.

- **`alpha`** gathers all implemented work; **`beta`** is the next train for main (owner, 2026-12-11). Alpha is the top
  of one growing stack: main, then the waiting trains, then everything newer. Nothing in it waits for what is below.
  1. When a writer ends, in success or failure, merge its committed head into alpha in the same pass, reviewed or not.
     A merge conflict you cannot solve at once is skipped and given to one fixer; the next head goes on.
  2. Every writer starts from alpha's newest commit that passed the small check (format, compile, affected tests);
     never from main, a train or another batch. While alpha is red, one fixer repairs it and merging goes on.
  3. A finding or a red is repaired once, on the batch it belongs to, and the repair is merged into alpha at once, so
     the writers above it get it.
  4. A red that alpha shows without the batch is alpha's, not the writer's: the batch still goes to review.
  5. A batch that still fails after two fix rounds or 30 minutes is taken out by a revert on alpha; its items reopen
     and the batches after it stay. A later repair restores the change explicitly: git remembers the reverted merge.
  6. Reviews and small tests run on the batch's own change; the full test run only on beta.
     Every fix round, of a batch or of a train, runs the tests that failed last first and only those until they are
     green, then the full selection once (owner, 2026-12-12). A brief for a red names the failing test ids and the
     command that runs just them; one writer per cause, not one writer for every red at once.
  6a. Beta is cut and published by the land driver (`plangraph land-train`), never by hand. A red train lands its
     green part: the batches the failing tests do not touch go on, the red batch goes back to one writer with its
     failing tests, and the next small train starts at once (owner, 2026-12-12).
  7. Beta holds accepted batches only and leaves a stuck one behind: four batches, one more after a green train, half
     after a red one, never over eight. Alpha has no limit. At most two trains are in the full run; the review of a
     train runs beside its CI; the first that is green and accepted lands, the other is put on the new main. A batch
     that needs an unaccepted one waits for it, by name, and nothing else does.
  8. At the start of a session and of every pass: merge unmerged heads, fill every writer place, then read reviews
     and CI. "Waiting for train X" is never a reason for an empty place, and never stands in a handoff.
- The keeper never stops work: items close when production lands; nothing waits for a keeper state. The close
  is one scripted step after the rollout (GO row, deploy rows, `close-merged`; `references/landing.md`).
- Exactly one full CI run per production candidate: the pull request into the production branch, opened
  first; never a manual dispatch on the same commit.
- Closing items after a landing is the keeper's own automatic job; no session spends turns on it.
- A train lands by fast-forward of the production branch to its head as soon as its parts are reviewed and its
  CI is green: this is the owner's standing word, no word per train. Build the next train as soon as one
  head is accepted. Main standing still is a defect. His word is still needed for a keeper schema change, a
  keeper restart and the feeder switch.
- The hosts update themselves: host-sync on every host installs the new main. Only read it back; never update
  a host by hand. A host that stays behind is a product defect, fixed in host-sync.
- Other rollout and rollback steps are code (precondition, change, readback, rollback per step), run dry first, reviewed by
  another family before first use.

## Rhythm and cost

- Work in 30-minute passes: read inboxes, agent results and CI only at the pass and handle them together;
  between passes wait on one background command. Immediate action for production breaking and for
  a writer that ends BLOCKED on review: seat its head at once, so no review round waits for the next pass.
- Cost efficiency: delegate reading and writing; parse large replies with scripts instead of reading them;
  no review rounds, questions or relays the owner did not ask for.
- Hand off at 500k tokens of context (sessions and successors alike); an intense planning session does not
  compact.
- One live session per role. The handoff's ready step launches the successor directly and confirms its first
  answer before the predecessor stops; a boot-time watchdog only resumes the newest real session and counts a
  resumed interactive session as live.
- Long outputs (CI logs, full test runs) go to a temporary file first and are scanned by script; the file is
  deleted once the facts are out, so nothing is rerun because a filter swallowed it.
- Report to the owner at most every 30 minutes, six lines, only what changed; nothing else unless he asks.

## Quality

- Every issue becomes a lesson row and a keeper item whose done criterion is a gate, check or test that stops
  the issue from recurring; a note to be careful is no fix. This is the last step of every pass: each error,
  refusal, wait or repeated hand step since the previous pass gets such an item (or `plangraph lessons seen`
  on the existing one) and a place in a batch. A workaround alone is not handled.
- Most frictions are known ones. Search the whole keeper first and reopen or extend; a new item only when
  nothing matches, and it states everything its writer needs: `skills/plangraph-oversight/references/item-standard.md`.
  The same standard holds for old items: fill in what is missing before they go into a batch.
- Review seats are Muse Ember and SubQ Savant, both at max effort, the cheapest fast pair of two families (owner,
  2026-12-11, D-7206). SubQ trains on what it reads: never give it private code.
- A session that ends without its result (time, quota, crash) is continued, never thrown away: resume it, or give its
  chat to another model that goes on from there (owner, 2026-12-11). A new start only where no chat was kept. A chat is
  deleted only when its purpose is fulfilled: the review has its verdict and the successor has used the chat.
- A large head is reviewed in small parts side by side, one seat per part, never by one seat over the whole diff
  (owner, 2026-12-11): a review of 167 files took over an hour, parts of it run at the same time. The split, the
  seats and the joined verdict are code of `plangraph review` and the writer worker, not a hand step.
- A session start never fails, and a working successor retires its predecessor (owner, 2026-12-11, D-7205); test the
  start with a dry run before the ready step. The successor runs on Opus at medium effort.
- The basic-analysis project has its own writer limit and does not count in the fleet's (D-7205). A small fix such as a
  version pin gets no extra full CI run.
- Builds reuse earlier work on every host: incremental, one warm target per writer, one cargo command at a time.
- All code is Rust; the whole code base moves to Rust. Python is frozen: no new or changed Python, a fix becomes
  a Rust implementation and the Python is deleted (owner, 2026-12-11, D-7207). One implementation per
  capability; no duplicate names.
- Reviews look at the connected area, not only the diff; a vacuous test is test gaming.
- Every alarm or warning of a regular check (feeder, disk guards, liveness, CI) lands in the findings inbox by an
  algorithm, not by someone looking.
- An orchestration step done by hand twice (dispatch, parallelism, placement, rotation, merge, close) becomes an
  item that turns it into an algorithm of the product, so plangraph delegates without a model.

## Other sessions

Send another session a message only when an item cannot go on without it. Starting, resuming and replacing
sessions is code on the session's own host (the ready step and the boot resume); no session asks or tells
another to do it, and a start that fails is a defect of that code, fixed there.

## Asking the owner

Ask only what is his: money, secrets and auth, deleting user data, host network and firewall, permission
settings, a keeper schema change or restart, the feeder switch. A green reviewed train, the host update by
host-sync and everything off production need no word. When he is away, continue on the defaults he accepted and keep a two-minute summary
ready: what landed, what is green, what is red, what he must decide.

Decisions of these kinds are the attended session's own, confirmed by the owner (2026-12-11, D-7211); take them
without asking and name each in the next pass report as `Decided: <what> (<D-id>)`: when a new gate starts to bind; repairing
commit trailers of unpushed integration history (code unchanged); deleting tests of a retired capability under its
decision; closing a pull request whose commits travel in beta; repository merge settings; guards that keep the session
on the routed models; freeing or protecting rebuildable build state on a host; beta as all of alpha with open findings
fixed in the next train; switching on automation that lands with beta; closing items an audit shows as built after the
landing. Ask only for the list above.

A question never stops work. The owner answers when he has time: the question waits in the next summary, and
everything else continues, work stacked on a train that waits for its merge word included. Open no question
dialog, and make no tool call that can open a permission prompt; a session once stood still for six hours on
one. Every launch and every resume passes the launch record's permission mode, model, effort, context caps and
MCP configuration. Set a recurring 30-minute wake-up at the start of a session and after every resume, so no
single wait can stop the passes.

## How this intent survives a handoff

Sessions load the skill from the main checkout, so an order written only on a branch, in a handoff or in
memory reaches no successor. The handoff, the card and the successor's brief have one fixed form each, in
`skills/fleet-handoff/SKILL.md`; they hold state, never rules. A new standing order goes into this file in the same turn and into the next train
to main; until it lands, every handoff names the branch and commit to read first. Generic fleet lines (send
routing a BLOCKED line, wait for a router decision id) do not apply to the attended session.
