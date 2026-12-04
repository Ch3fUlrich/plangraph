# Train selection model

This executable specification describes one repository's train actors. Each call
is an atomic step. The registrar records current part heads and their declared
parents. Review ACCEPTs bind a run to one exact part or train delta. Freeze takes
an ordered dependency-closed selection from the reviewed queue. Push binds the
selection to the base, head, tree and manifest used by replay. Arrivals remain
queued for the next selection. An unpushed cutoff closes only its own frozen
train, leaving the queue intact.

Dependency closure starts with the exact heads landed by earlier model trains.
A declared parent must be in that set or earlier in the frozen selection.
Production's Git ancestry check for parent heads already reachable from the
base is outside this model's scope, so externally landed parents do not
satisfy model dependency closure.

The publisher takes a successful replay, an accepted delta seat and a projection
of the full-host receipt for the latest attempt. The receipt verdict stands for
the shared host producer's checks, including Windows and the complete shard
matrix. The model leaves parsing, job names and the receipt wire format with that
producer. The evidence fixture treats these as protected actor inputs.

The merge step compares the published row with the current train, main tip and
latest full main run, and the latest train attempt. It advances the simulated
main tip in that same step. Main then needs a full green run for the new tip
before another freeze. The test permutations exercise arrivals, publication,
consumption, a new run attempt and main going red in every order.

The crate is a dependency-free workspace member so affected Rust checks run
the model and its fixtures. The GO row is an in-memory value. Publishing or
consuming a live GO, the separate human authorization, actual timestamps and
rollout wiring are outside this model.

## B2 and B6 handoff fixtures

B2's `fast-checks --verify-full` verifies the registered host, run, job, required
suites and report digest against the admitted evidence. The model fixture
projects the verified head and tree into the suite receipt and takes the train,
base, manifest and attempt association from trusted admission. Both head and tree
must match the pushed train before the model can publish a GO.

B6's rollout sequence takes the landed revision. The fast-forward fixture uses
the train head as that revision and exposes it only after `land` succeeds. A
red main blocks selection and settlement even with a green suite and an
accepted delta. When main recovers, settlement requires a row published against
the new main observation. For integration, settlement supplies the verified merge
SHA to B6, whose host scope and protected run token govern apply.

## Protected GO fixtures

The fixture uses saved synthetic rows from `plangraph router go-row` and
`go_key_block`. The keeper's GO-row checker validates delivered key scope.
Its decisions reader checks the exact D-id, project, pull request and head.

The simulated protected branch appends only to the snapshot the caller read
and refuses an occupied D-id. The retry uses a newly serialized D-id and
keeps the competing decision. The model records its GO only after read-back
proves the exact row and the authorization still matches the current evidence.
The production publisher owns D-id allocation and the fresh read of
`origin/main`.

Run from the repository root after admission on the registered host runner.
The protected GO fixtures use the checkout's Python environment.

```sh
cargo test --locked --offline --manifest-path rust/pg-train-model/Cargo.toml -j1
```
