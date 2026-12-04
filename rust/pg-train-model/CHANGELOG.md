# Changelog

## Unreleased

- Publish synthetic GO rows through a protected snapshot fixture. Confirm the
  exact row and current evidence before recording the model GO.
- Exercise protected GO read-back using offline decisions snapshots and the
  canonical keeper reader. Cover a competing D-id, missing and changed rows,
  and stale train evidence on retry.
- Exercise the verified host-suite head and tree and the landed rollout
  revision in offline fixtures, including red-main refusal and recovery.
- Add an executable model for the train selection, evidence and merge actors,
  with fixtures for refused evidence and interleavings across publication,
  invalidation and consumption.
