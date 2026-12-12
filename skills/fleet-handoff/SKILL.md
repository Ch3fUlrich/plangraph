---
name: fleet-handoff
description: Use when the context guard prints HANDOFF-NOW or HARD-CAP, or before an L1/L2 session stops. Writes the full handoff file plus the fixed status card next to it, checks the card with handoff-check, then runs the guard's ready step.
---

Source `router/config` in the router data checkout. Resolve
`bin/handoff-check` under `ROUTER_HOME`. It writes to `FLEET_WORKLOG` when
set and otherwise uses the fleet state worklog documented by the wrapper.

# Fleet handoff (every L1/L2)

1. Write the full handoff file `handoff-<YYYYMMDD><letter>.md` in the form below; commit and push as your brief says.
   At most 100 lines, exactly these headings in this order, an empty section is the line `- none`. It holds state
   only: a rule or a standing order goes into the role's skill, and the handoff names the skill.

```
# Handoff · <role> · <session-name> · <YYYY-MM-DDTHH:MMZ>
## Read first
- <skill and its standing-order file; the branch, when main does not hold it yet>
## Owner orders not yet in the skill
## Do now
1. <step with its exact command> (a recurring wake-up, when the role has one, is step 1)
## Branches
- main <sha> CI <run id, state>
- beta <sha> PR#<n> CI <run id, state>
- alpha <sha> tests <green | red: which | running: where>
- not in alpha: <run id> <sha> <why>
## Writers
- <batch> <run id> <host> <state> <next step>
## Reviews
- <batch> <run id> <seat> <verdict or running> <next step>
## Open for the owner
- <question> | default <x>
## Traps
```

   `## Branches` uses the fixed names of `skills/attended-implementer/references/operating-model.md`,
   "Integration and landing".
2. Write the card next to it as `<handoff stem>.card.md`: at most 40 lines, these 8 headings in this order, an empty section is the single line `- none`. Role is `L1` or `L2`.

```
# <role> card · <session-name> · <YYYY-MM-DDTHH:MMZ>
## Goal
## Keeper
- claimed: KEY (state, since HH:MMZ), ...
- ready next: KEY, KEY
## Done
- <MM-DDTHH:MMZ> <KEY|D-nnnn> <sha|PR#n> <evidence: CI run id / test / verdict>
## In flight
- <KEY> <run or session id> since <HH:MMZ> next check <HH:MMZ>
## Planned
1. <KEY> <why now>
## Open
- <Q-id|D-id|BLOCKED> <what> | default <x> | deadline <ts>
## Traps
## Drill-down
```

`## Done` lists everything finished since your previous card: one line each, UTC stamp, id, evidence. Write `-` for the sha only when nothing was committed.
`## Traps` records a capacity limit with its measured cause and the keeper item that fixes it.

3. Run `$ROUTER_HOME/bin/handoff-check <card> --log`. On exit 1 it prints one reason per line: fix the card and rerun until it exits 0. `--log` adds the new Done lines to `FLEET_WORKLOG`, each once.
4. Then run the guard's `ready` step with the absolute command from the HANDOFF-NOW or HARD-CAP line: `python3 <absolute-guard-path> ready <handoff-path>` (copy it from the message; the guard path differs per install). Never run the hook wrapper (`ctx_guard_session.py`): it has no ready step and exits 2. `ready` exits 0 only after it wrote the marker; on any other exit fix what it names and rerun. The watchdog relaunches you only from a fresh handoff plus card and alerts routing when a session at its cap has no marker.
5. Close out as your brief says (for example CARD-READY or RECYCLE-READY with the paths) and stop. Start no new work.

The successor's brief (the launch prompt) is the same text every time; only the bracketed parts change:

```
Restart from handoff <path>. Run `resume-digest` first.
Role: <role>, successor of <session>. Skill: <skill path>.
Model: <model>. Effort: <effort>. Caps: handoff <n>, hard <n>.
Read the skill and its standing-order file, then the handoff in full, and work its "Do now" in order.
Never stop or wait for a question: list it in the summary and go on.
Owner orders not yet in the skill: <none, or one line each>.
```

After a restart, run `resume-digest` first: it prints your card, keeper rows, live runs, git state and inbox on one page; read the full handoff only if that page is not enough.
