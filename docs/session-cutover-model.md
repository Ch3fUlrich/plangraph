# Session cutover model

B21 adds a synthetic supervisor over the S1 urgent timing model. The
`pg-session-supervisor` crate accepts logical-time inputs, declared job keys
and receipts for one role. It shares the S1 event ages, fallback, alarm,
notification and urgent receipt transitions. The supervisor owns the scoped
job records, waiter attempts and recycle handoff. All refusals leave the
entire role unchanged.

## Scope and ownership

Pass the role to `Supervisor::apply` and include the owner generation in
session-side inputs. Job inputs must name a job declared for that role.
A recycle reserves one slot against the current generation. Quiescence
requires the same slot, retires the parent and discards its waiter. Adoption
requires the quiescence acknowledgement and exchanges the reserved slot for
exactly one successor with the next fence. Pending urgent work and follow-ups
survive the exchange. Adoption can queue fallback work for the successor.
Only a receipt from the successor can acknowledge it.

B15 can call `Supervisor::projection(role)` for the owner fence, mode, life,
wake state, timing violations, adoption slot, waiter, last receipt and follow-up records. The
`urgent(role, event)` view supplies timing evidence from S1. Both reads
require the same role. They borrow or copy current state and never consume
receipts, advance time or invoke a transition.

## Timing and receipts

The supervisor requires the takeover threshold plus one pass to fit within
`SUPERVISOR_TAKEOVER_BOUND_SECS` (70 seconds). A pass checks every urgent
event, including events whose adapter has supplied no detection. Takeover
records the elapsed age and queues today's wake path. If the wake is lost,
the next pass retries it. The operator alarm is due at the configured receipt
ceiling, at most `URGENT_BOUND_SECS` (90 seconds, D-6578). At that timestamp,
an already recorded receipt meets the ceiling. A pass that runs while the
receipt is missing records the alarm, and a receipt later in the same tick
still meets the inclusive ceiling. Logical time advances on explicit ticks.

`FollowUp { at, .. }` models the absolute time argument for
`plangraph state follow-up --at T`. Each occurrence is keyed by job and due
time within the role. Cancellation requires the exact scheduled occurrence,
and a repeated request with that identity preserves its cancellation.
The router heartbeat and build-L1 beat have distinct occurrence kinds and
are keyed by kind and due time. A window end queues due occurrences for the
current owner. If the wake is lost, a supervisor pass retries the existing
queue. Only the current owner's receipt marks occurrences received. Active
roles refuse session cron registration, and an armed cron blocks activation.
The stop hook publishes a wait attempt. A confirmed death leaves the attempt
visible until the next pass re-arms it with a fresh attempt number. A receipt
binds the role, owner, job and attempt. Wake retry preserves the payload
already queued by that receipt. A retired owner can neither queue work nor
acknowledge it.

The role starts off. Shadow executes predictions against synthetic state.
Rollback restores the off path, drops the shadow wait and preserves the
owner fence and pending work. Active requires an explicit configuration
policy and a separate GO input for the same role. Revoking GO from active
restores the off path. The batch uses the default shadow-only policy
throughout. S1's active timing scenarios continue to exercise the
pre-existing model interface.

The urgent timing model's `Recover` transition uses the same replacement
authorization as `BeginRecycle`. The role must be active with a live GO,
the predecessor must be stopped or idle with a ready card, and any earlier
replacement must be resolved before recovery can reserve another slot.

## Version 1 fixtures

Each JSON trace declares `version`, `role`, `jobs` and ordered `steps`.
An optional `policy` field allows an explicit GO in an offline role switch.
Events 0 and 1 represent a GO row and a lease-margin event for the fixtures.
Their synthetic timing allows one 20-second pass from takeover eligibility
to the 70-second takeover limit, with a 90-second receipt ceiling. Each step
carries a tagged `input`, may override the caller `scope`, and can assert
selected fields in `expect`. Omitted observations are unconstrained. An
omitted denial requires success. Follow-up assertions read the first
declared job. The replay reports the failing step and field, and verifies
refusals leave the state intact.

The timing trace places the first eligible simulated pass for the hung
adapter on its latest allowed boundary at 70 seconds. The waiter trace
exercises a post-hook death, deadline refusal, re-arm and stale receipt. The
recycle trace exercises quiescence, fence exchange, follow-up delivery and
shadow rollback.

The supervisor crate is nested under the cutover model with its own workspace
manifest to keep the change inside B21's write set. Its host selector is
`cargo test --manifest-path rust/pg-session-cutover-model/supervisor/Cargo.toml -p pg-session-supervisor`.
The S1 regression selector is
`cargo test --manifest-path rust/Cargo.toml -p pg-session-cutover-model`.
