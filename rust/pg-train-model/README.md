# Train selection model

This executable specification describes one repository's train actors. Each call
is an atomic step. The registrar records current part heads and their declared
parents. Review ACCEPTs bind a run to one exact part or train delta. Freeze takes
an ordered dependency-closed selection from the reviewed queue. Push binds the
selection to the base, head, tree and manifest used by replay. Arrivals remain
queued for the next selection. An unpushed cutoff closes only its own frozen
train, leaving the queue intact.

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

The crate is a standalone workspace so model review and host tests can precede
landing CLI integration. The GO row is an in-memory value. Publishing or
consuming a live GO, the separate human authorization, actual timestamps and
rollout wiring are outside this model.

Run on a host runner from the repository root:

```sh
cargo test --locked --manifest-path rust/pg-train-model/Cargo.toml --test model
```
