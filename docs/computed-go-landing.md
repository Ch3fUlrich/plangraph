# Scheduled computed-GO landing

`plangraph land-train tick` accepts an optional `computed_go_request` path in
its JSON configuration. The file names one train to consider before starting a
new selection. If the file is absent, the tick continues its normal closing
work. Publish or withdraw the request atomically.

The request's `proof` object contains the `go-collect` flag names without
leading dashes, with string values. Supply `manifest`, `open`, `freeze`,
`result`, `parts`, `pr`, `ci-run`, `attempt`, `data-repo`, `item`, and
`review-run`. Supply `resolution-log` and `protected` when the replay requires
them. The tick replays the train, checks its delta review, and collects live
evidence from the forge and the protected decisions log. The computed GO must
bind the exact repository, PR, base, head, tree, manifest, CI run and attempt.

Start with tick `mode` set to `shadow`. The `would_land` record includes the
PR, base, head, tree and observation time. Compare those fields with three
hand-merged trains and record the PR numbers before enabling scheduled landing.

For an apply-mode request, add a `land` object with the existing batch name
as `batch`, the path to its exact-head approval as `approval`, and the `go_row`
path when required for a schema migration. The tick delegates to `merge_batch
land` with that batch and PR. Its existing protection, CI and settlement checks
still apply. Retire the request after the train lands.
