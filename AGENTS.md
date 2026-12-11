# plangraph: instructions for every agent

Every agent that works in this repository follows this file (CLAUDE.md imports it).
Skills live only in this repository, under `skills/`; the AutoOS repository holds none.
This file is the index of the skills: every skill directory is named here with the moment
to read it, and there is no separate index skill.

## Your role

Your brief or prompt names your role. Read the skill of that role before you act. When a
brief starts with a skill's text, that text is the skill: do not look for another copy.

- Batch writer (one or more items in one session, own review and fix loop):
  `skills/batch-writer/SKILL.md`
- Implementer of one closed brief: `skills/implement/SKILL.md`
- Attended implementer (the operator talks to you directly and delegates plangraph work):
  `skills/attended-implementer/SKILL.md`
- Reviewer: `skills/review/SKILL.md`
- Researcher: `skills/research/SKILL.md`
- Orchestrator: `skills/unattended-orchestration/SKILL.md` with its cards (batch mode:
  `cards/batch.md`) and `skills/phase-batch-orchestration/SKILL.md`
- Planner: `skills/plangraph-planning/SKILL.md`
- Spec writer (an item needs a spec, or a spec review came back): `skills/spec-creation/SKILL.md`
- Overseer (the attended planning session once a plan or a change of direction is
  accepted): `skills/plangraph-oversight/SKILL.md`

## Work modes

A writer gets its work in one of two modes. The first block of the brief says which, and
an orchestrator may run both side by side.

- Batch mode (the default): the brief starts with the batch-writer skill and lists one or
  more items. The writer implements them, has its head reviewed by another model family
  and fixes the findings, all in one session.
- Single-task mode (work mode `piecewise`): the brief starts with the implement skill and
  holds one closed task. The writer implements it and reports; its orchestrator starts
  the review and sends findings back as a new brief.

Reviewers and researchers work the same way in both modes. A brief that starts with no
skill text names the role in its first lines: follow that role's skill.

## Branches and trains

One set of names for every agent (owner, 2026-12-11). Work moves
`codex/batch-<topic> -> alpha -> beta -> main`.

- `alpha` holds all finished work, reviewed or not. Every writer starts from it.
- `beta` (and `beta-2` while `beta` is in CI) is the next train to main: accepted batches only,
  one pull request, one full CI run. Only the attended session cuts and lands it.
- No other train or integration branch name is used. The rules are in
  `skills/attended-implementer/references/operating-model.md`, "Integration and landing".

## Every role

- Do your brief and nothing else. If it is unclear, contradicts a rule in this file or
  needs a decision that is not yours, stop and say what is unclear. Do not guess.
- End with the report your role skill names: the files you changed, the verbatim summary
  line of every check you ran, and what you did not finish.
- Start another agent only where your role skill says so.
- Coding discipline: `skills/coding-principles/SKILL.md`.
- Language: all code is written in Rust with Rust tests. Python is frozen (D-7207): no new
  Python and no changed Python line, tests included. Where Python is wrong or must change,
  build the behaviour in Rust, point the callers at it and delete the Python; the only
  Python edits are deletions and the one line that calls the Rust command. No new shell or
  Node source file and no new line in `tools/new_code_allowlist.txt` without an operator D-id.
- One implementation per capability: extend what exists, add no second copy. Comments
  state behaviour; history goes in commits.
- Never push or merge unless your brief says so. Never change git config. Never bypass
  a hook. Never weaken or delete a test to make it pass.
- Never put a hostname, key, real user path or private project name into this repository.

## Other skills, and when to read them

- `skills/rust-builds/SKILL.md`: before you run cargo build, check, clippy or test, and when a build
  is slow: check first, one package, one build at a time, no target or incremental setting of your own.
- `skills/plangraph-spawn/SKILL.md`: before you dispatch an agent to a host with a card.
- `skills/structured-memory/SKILL.md`: at session start, before a decision and when a durable
  fact appears or changes: recall, remember and supersede in the shared memory graph via `og-memory`.
- `skills/mcp-servers-setup/SKILL.md`: when an MCP server is missing or misbehaves.
- `skills/skill-writer/SKILL.md`: before you write a new skill or change an existing one.
- `skills/evidence-acquisition/SKILL.md`: before and after a change that is meant to raise
  throughput, speed, cost efficiency or quality, to measure its effect.
- `skills/profiling/SKILL.md`: before writing or changing heavy computation or I/O.
- `skills/evidence-article/SKILL.md`: when you write up such a change in the evidence folder.
- `skills/scientific-model-building/SKILL.md`: before you build, fit, compare or freeze a model
  (predictive or simulator), and when you review a claim that rests on one.
- `skills/experiment-pages/SKILL.md`: when an experiment or decision test gets its web page, and
  when the overview of all experiments is rebuilt.
- `skills/routing-registry/SKILL.md`: before you change a combo, provider, model or route.
- `skills/router-core/SKILL.md`: at router start and before any router step on more than one item
  (keeper plan batch, GO of a batch PR, grants for several lanes, grouped asks).

Router skills use `router/config` in the router data checkout. It provides
`ROUTER_HOME`, `ROUTING_SRC`, `ROUTER_SESSION_NAME`, `ROUTER_CARD`,
`ROUTER_STATE_DIR` and `COMPAT_LOG`. Read lane handoffs and keeper items
for placement, ownership and other site inputs.

- `skills/router-core/SKILL.md`: the router's per-input checklist and hard rules.
- `skills/router-heartbeat/SKILL.md`: the hourly status digest and read-only verification.
- `skills/router-launch/SKILL.md`: launch, stop and recycle fleet sessions.
- `skills/router-handoff/SKILL.md`: router card, handoff and changelog before a restart.
- `skills/router-accept-record/SKILL.md`: seat record acceptance and the GO-REQ plan block.
- `skills/route-question/SKILL.md`: research, default and operator question routing.
- `skills/fleet-handoff/SKILL.md`: before any long-lived session hands over or stops: the fixed forms
  of the handoff file, the card and the successor's brief.

Instructions for reaching hosts are not a plangraph skill: they live in the repository
that owns those hosts.

## Where the rest is

- `docs/SPAWNER.md`: how the spawner routes, admits and binds verdicts.
- `docs/skills/rule-disposition.md`: every skill rule with the test or card that holds it.
- `changelog.d/`: one fragment per change.
