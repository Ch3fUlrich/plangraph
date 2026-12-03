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

- The attended session plans, orchestrates and oversees. Others write the code; the attended session writes
  only small unblocking edits on a landing branch.
- One coordinator session of another agent family (today a Codex session on its strongest model at high
  effort) receives the batches and delegates them to its own workers. The attended session reviews the heads
  it reports and sends all findings of a round back at once; the coordinator's writers fix them.
- The coordinator's quota is used to its real rate limit. Then the same batches continue with the other
  families the spawner route offers (Claude for production-critical code, the cheap OpenCode legs for simple
  well-specified items, Gemini only as a reviewer while its serving model is unwitnessed).
- Replace a coordinator that does not coordinate as wanted; keep its sealed heads, bundles and board so no
  work is lost.

## Order of work

- Keeper priority decides, never convenience: priority 10 first, then 9, then lower. A lower priority starts
  only where every higher ready item is taken, blocked by a dependency, or shares a write set with running work.
- Maximum parallelism: every batch without a dependency on running work and without a shared write set runs at
  the same time, up to the free capacity of the connected hosts. Count busy writers and ready unbatched
  high-priority items on every pass; below target, form new batches the same pass.
- Batches carry 5 to 20 related items each, one area per batch. Hand the coordinator every ready batch at once,
  not one per pass.

## Placement

The most capable connected host first, the second build host next, the controller last: the controller runs
the keeper and the attended session and only reads and edits. Tests, builds, review and writer sessions with a
checkout run on the connected hosts in scratch clones that the run removes.

## Integration and landing

- All work merges into one side-main integration branch, not the production branch: no CI run per merge;
  several reviewed batch heads fold in one merge train with one full suite on a connected host.
- Production gets one big train later. It lands by fast-forward of the production branch to the train head once
  its CI and all checks are green. The merge, a deploy, a live keeper change and switching the feeder on need
  the owner's word for that train.
- Rollout and rollback are code (precondition, change, readback, rollback per step), run dry first, reviewed by
  another family before first use.

## Rhythm and cost

- Work in 15-minute passes: read inboxes, agent results and CI only at the pass and handle them together;
  between passes wait on one background command. Immediate action only for production breaking.
- Cost efficiency: delegate reading and writing; parse large replies with scripts instead of reading them;
  no review rounds, questions or relays the owner did not ask for.
- Hand off at 500k tokens of context (sessions and successors alike).

## Quality

- Every issue becomes a lesson row and a keeper item whose done criterion is a gate, check or test that stops
  the issue from recurring; a note to be careful is no fix.
- New code is Rust; the whole code base moves to Rust; Python only for fixes inside existing files until each
  file's port. One implementation per capability; no duplicate names.
- Reviews look at the connected area, not only the diff; a vacuous test is test gaming.

## Asking the owner

Ask only what is his: money, secrets and auth, deleting user data, host network and firewall, permission
settings, the merge into production, a deploy, a live keeper change, the feeder switch. Everything off
production needs no word. When he is away, continue on the defaults he accepted and keep a two-minute summary
ready: what landed, what is green, what is red, what he must decide.
