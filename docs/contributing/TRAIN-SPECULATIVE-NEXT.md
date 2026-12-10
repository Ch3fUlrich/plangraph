## Speculative next-train build and land (`TRAIN-SPECULATIVE-NEXT`)

`tools/merge_batch.py build --on <train>` builds a candidate train on the pushed head of an
unlanded predecessor train instead of waiting for `main` to advance (`plangraph land-train
speculative-base`). The batch state records `predecessor: {name, head, pr}` and `pr_base:
batch/<predecessor>`, and `tools/merge_batch.py push` opens the candidate PR against
`batch/<predecessor>` with the `ci-full` label so `tools/ci_select.py full_run_required`
runs full CI on the candidate while the predecessor is still in CI.

`tools/merge_batch.py land` evaluates the candidate through `plangraph land-train
speculative-land` (`rust/plangraph-cli/src/land/speculative.rs`):

- Refuses while the predecessor PR is open (or merged without a merge commit while `main` is
  not at the predecessor's head).
- Accepts only when `main`'s tip is the predecessor's merge commit, descends from the
  predecessor's head, and has an identical tree (or when `main`'s tip is the predecessor's
  head after a `tested-ff` landing), then retargets the candidate PR to `main` and lands.
- Discards the candidate (closes its PR and cleans up its worktree, branch, and state) when
  the predecessor closes unmerged, `main` moved past the merge commit, or trees differ.

Every build and land admission decision appends one structured record to
`speculative-trains.jsonl` in the telemetry directory.
