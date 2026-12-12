---
name: plangraph-oversight
description: Use in the attended planning session once a plan or a change of direction is accepted. Check every beat that the change reaches code, production, the keeper and the running agents; turn every gap into a keeper item in the same turn; route decisions to routing and mechanical work to the orchestrator.
---

# plangraph-oversight

A planning session that changed direction stays on as the overseer. Its job is to make the
change real fast: nothing counts until it runs in production and the agents follow it.
Merged is not done. Defined is not done. A rule that only a session applies by hand is not
enforced.

## Roles

- Overseer (you): measure, find gaps, write keeper items, report to the operator. You do
  research and planning only.
- Routing: decision ids, priorities, edges, cancels, rule text, GO rows, closes. Ask it for
  every one of these; never set them yourself.
- Orchestrator: claims, batches, launches, deploys, sweeps. Send it the work; never do it.
- Resolve the live session name of a role right before every message; sessions hand off
  often and an old counter name fails.

## Every beat

Measure each line from its source, never from memory or an earlier message. Report the
number with its time. Then run the detection checks of `references/detection.md`: run endings by
layer, writers told to commit again, flaky tests on unrelated heads, build capacity, review seats,
lapsing claims, quota runway, duplicate work, stale waits and changes on the same path.

1. **Landing pace.** The objective is real work merged per time: items and batches merged
   on main per hour, today and over seven days, against the milestone in force (rule 3.74).
   Trains are the method, not the measure: they merge many ready parts at once so that fewer
   CI runs are needed. Every ready part rides; a part that fails is dropped from the train and
   fixed outside it. Report train attempts, CI runs per merged item, and how many attempts
   failed on a part defect. A train's duration is not the measure.
2. **Fix rounds.** Rounds per open batch by cause (review finding, red CI, rebase, fast
   check). Every fix round counts. After 3 rounds without fewer failures plus HIGH and MED
   findings, the batch is replanned on a stronger model while the writer and the review seat
   stay as the rule in force names them (rule 3.35); the ceiling is 8. A batch past that is a
   finding now, not later.
3. **Merged but not live.** Units, timers and binaries on main that are not installed and
   active on their hosts; env files a unit needs that are missing; items whose done
   criteria name a live run without live evidence. Give the age since merge.
4. **Merged but not closed.** The count of open items whose work is on main, and the keeper's
   refusal class for each group. A class that repeats is a defect in the close path, not a
   queue to work by hand.
5. **Placement.** Runs per host and role against free memory. All writers on one host while
   another host admits is a finding, even when the placement items are done.
6. **Reviews.** The seats actually used per head against the rule in force: one smart seat,
   or two seats of two different families when only weaker models serve. Count seats that
   ran against the rule.
7. **Telemetry alive.** The collectors and watchdogs that would catch a broken feeder,
   lander or close timer are installed, running and recent. A silent watchdog is a finding.
8. **Work moving.** Read the idle line first: minutes since the last item closed, items
   claimed and by whom, open priority-10 items. No item closed for 120 minutes while
   priority-10 work is open is an alarm. Report it first and find the cause the same beat.
9. **Claims worked on.** Every claim with a live lease shows work: a running writer that has
   made a commit, or keeper activity within 60 minutes. Name each holder with idle claims,
   including chatgpt-main and the feeder. A writer that ends without a commit releases its
   claims; ask its owner, or release them yourself where a grant allows it.
10. **Holds owned.** Every pause file, stop or rule hold (feeder.off, a disabled timer, a
    writer stop) names its owner, its lift condition and a deadline (rule 3.112). One without
    them, or one older than 6 hours whose condition is met, is a finding.

The host timer pg-idle-alarm on the keeper host checks lines 8 to 10 every 15 minutes and
queues one URGENT line for routing, plan-order and plan-roadmap. Treat its line as data, not
as the check: a silent alarm is itself a line-7 finding.

## Data for every decision

- Every proposal, priority, cap, threshold and cause you send names its data and reasoning:
  the source (telemetry query, keeper read, git range, file and line) and the number
  (rule 3.76).
- Where the data is missing, mark the proposal `EXPERIMENT` with a measurement plan: what is
  measured, for how long, and which result keeps it. Never decide on a number or a cause
  without one of the two.
- A cause of slow or failed work is claimed only from this system's own numbers. A ruling,
  plan row or message that carries neither data nor an EXPERIMENT label is a gap: file it
  against the gate item of rule 3.76.

## Every gap becomes an item, the same turn

- Search the keeper snapshot by topic first; extend an open item rather than add a second
  one. Edit an open unclaimed item's text; ask routing for anything else.
- A new item follows `references/item-standard.md`: search the keeper first, then every field its
  writer needs, so that no writer has to search for it.
- A failure of your own work is a lesson item too, filed in the same turn.
- Check a claim of a research run, a seat or another session against the source before a
  decision rests on it.
- A fix that only keeps an item open (a guard, an alert) is not the fix; name who deploys or
  runs the work.

## Specs before work

- The feeder takes an item only with its spec: docs/specs/<ID>.md, .card.yaml with the write set
  and .tree.tsv. A batch takes an item that meets `references/item-standard.md`; the writer gets
  its files and symbols from the item and never has to look for them.
- An item that falls short is the planning session's work before it is handed out, not the writer's.
- A change that starts agents (launcher, feeder, policy, host setting) goes live on one host
  first until one live run there commits (rule 3.112). A dry run or a started line proves
  nothing. The next host is a separate step with its own readback.

## Turning the plan into work

- Ask routing for the priority order in one batch: speed and token waste first when the
  operator says so, then the rest. Re-rank when a measurement changes the order.
- Send the orchestrator concrete batches: 5 to 8 related items, one area each, disjoint
  paths, unclaimed keys only.
- A part that changes how all tests run lands alone.
- A batch joins a train after its fast checks. The ordinary full run is on the train head (rule 3.39);
  only a part that changes shared tests runs full CI on its own head.

## Own writer lanes and landing

- Work in batches of related items as the batch definition groups them (one area, disjoint
  paths): one writer brief carries every item of the batch, and each distinct batch head
  gets one fast-checks run, one review round under the seat policy and one fix round
  for all findings. Never one writer, brief or review per item when the items belong to one batch.
- A ready head (review ACCEPT, fast gates green) goes to the orchestrator's landing train with
  its head sha, item keys and evidence (rule 3.39). The overseer sends no GO-REQ and merges
  nothing itself while the orchestrator runs trains.
- A single item merges alone only when no other item or batch is ready to merge at that moment;
  it then takes one GO-REQ for its exact head. A head that turns ready before that merge rides
  the same train.
- Never re-merge one head per main move. A head that falls behind waits for the next train,
  which merges main once for all its parts.
- Each new head (fix round or re-merge) costs a full fast-checks run (25 to 40 minutes on the
  workstation) and model tokens. Report them per merged item every beat and stop a pattern that
  repeats.

## When something breaks or waits

Act without being asked; the operator expects the overseer to see a bottleneck first.

- Question every wait. Any step that takes more than twice its usual time, or more than
  15 minutes (fast-checks, CI, a review seat, a GO, a train), gets measured the same beat:
  where the time goes, from logs and run records, with numbers.
- Ask why the work runs at all before asking how to run it faster: a check that cannot fail
  for this change (a full suite for skill text, a re-merge of disjoint files, a review of an
  unchanged patch) is waste; propose removing it.
- A repeat is a defect. The second time the same failure or wait appears, file it on its
  keeper item (or a new LE item) and propose a fix in code to the operator with the measured
  cost, a recommended option and what you start if he agrees.
- Diagnose what breaks and route the fix at once to its owner (orchestrator, writer, routing).
  Fix yourself only a keeper item, a brief or a plan text. Ask routing
  only for decision ids, grants and GO rows, and keep working while it answers.
- Report the bottleneck in the next operator summary even when nobody asked, with the
  number, the cause and the fix in flight.

## Operator

- Relay every operator answer or order to routing verbatim, with its time, and ask for the
  decision id. Write the answer into the plan once routing has the id.
- Ask the operator only what is his: money, access and secrets, public, irreversible, live,
  taste. One question, with options, a default and the consequence of no answer.
- Report outcomes with exact numbers, ids and times. Say plainly when something is not done.

## Waiting

- Wait with one background command that exits on the condition: done, stalled for a set
  time, or a deadline. Never a polling loop of model turns.
- Name the watcher in the handoff card, so the successor restarts it.
- Find the cause of a build wait. Check the lock and its holder, then compare
  effective CPU, available RAM and build-disk space across eligible hosts.
  Use load-balanced placement when another host admits, and file a keeper
  item with the measurements and the cause of the bottleneck.

## Done for a change of direction

The change is done when the rule or decision is carried by code or a skill that the agents
read, the code runs on its hosts, the keeper shows its items closed, and the telemetry that
would show a regression reports. Until then it is open work, and this skill applies.

Run `plangraph router ruling-row ROW.txt` before recording a ruling or proposing a change about the system's cause, size or time. Use the structured citation in [Routing](../../docs/routing.md#checking-measured-rulings).
