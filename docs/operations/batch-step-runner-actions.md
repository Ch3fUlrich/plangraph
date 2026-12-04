# Batch step providers

`pg-spawnd batch-steps` claims ordered items through `pg claim-batch` on the admitted tool PATH. It repeats an uncertain claim with the same `PG_IDEMPOTENCY_KEY` and releases only acknowledged epochs from a definitive refusal. A caller can pass ordered `batch_claims` with `key` and `epoch` on the admitted request to avoid claiming twice. Before each dependent action, the runner checks that Keeper renewed the saved epochs.

The CI classifier receives one JSON object on stdin with `repo`, `head` and `pr`. It must echo that tuple and supply `classification` (`green` or `red`), `run` and `attempt` for the authoritative completed test attempt. The command has a 30-minute bound.

The train provider receives `repo`, `batch_key`, `head`, `pr`, `run` and `attempt` from the saved green CI row. It must reconcile by that tuple and return it with `train` and `manifest` only after verifying inclusion. The caller supplies a stable `PG_IDEMPOTENCY_KEY` across attempts and bounds each call to two minutes. A red row ends the batch before train admission.

Use audited, absolute provider executables pinned by the admitted card. The command consumes their receipts. Provider deployment and feeder rollout are separate work.

The worktree step needs at least 5 GB (the native writer disk floor) and checks it twice: before the worktree is prepared and again after creation, because the checkout itself consumes disk. Either refusal is `disk_low`.

Before a review, the runner requires the exact-head fast-check stamp and records the review basis. When the reviewer reports `base_stale` (the basis moved after the saved checks), the runner re-runs fast checks to publish a new stamp and basis, saves the stale report as `review_base_retry`, and retries. The first review plus its retries never exceed `REVIEW_TRIES` (three) reviews in total; a third stale report fails the step.
