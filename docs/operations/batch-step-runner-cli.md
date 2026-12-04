# Batch step runner command

The Linux `pg-spawnd` binary registers `batch-steps`. A local `$HOME/.config/plangraph/feeder.off` hold refuses the command before it opens the request. The command uses an existing, locally admitted native run. Feeder dispatch is pending.

The offline runner test feeds a synthetic JSON plan to `pg-spawnd steps`. Its fixture agent calls the same command dispatcher with fake actions, interrupts after the first saved review, and checks that the saved rows and writer session survive relaunch.

The Linux command accepts the following arguments.

```text
pg-spawnd batch-steps --repo DIR --batch-key KEY --item ITEM [--item ITEM ...]
    --base SHA --brief FILE --steps FILE --request FILE
    --ci-class-command FILE --train-join-command FILE
```

Pass an absolute canonical repository directory, absolute file paths, the full lowercase Git commit ID, and the ordered item keys from the card. The brief must match the request prompt byte for byte. The CI classification and train-join providers must be executable files for a fresh run. A restart skips that executability check because a terminal replay may outlive a decommissioned provider; a provider that disappeared mid-run surfaces later when `ci_class` or `train_join` invokes it.

The admitted card must bind `batch_steps` with `base`, `batch_key`, `repo`, `origin`, `ci_class_command` and `train_join_command`. The existing `base_ref`, `push_ref`, local host, tool PATH and admitted item keys must match the native record. The command checks both origin fetch and push destinations. It refuses legacy writer start or resume after the record is bound to a batch steps file.

Restart with the same arguments and admitted run. Before dispatch, the runner validates the saved inputs, checks the steps file against the SHA-256 in `batch-steps-inputs.json`, and validates the v1 rows. An intent whose exact row is present can be cleared on restart. Preserve the steps file and sidecars together. An interrupted checkpoint write can leave the digest ahead of the rows. That mismatch, an older binding without a digest, or an intent without a matching row requires reconciliation before another attempt.

The steps file may not use a name the runner keeps in the run directory: `native.log`, `native.last`, `ledger.jsonl`, `ledger.lock`, `reviews` and `worktree` are reserved, alongside the request, record and checkpoint files. A restart reports its own terminal row with `resume_number` advanced by one from the saved record, so the writer ledger accepts the new row.

The dispatcher emits one JSON receipt with `batch_key`, `steps`, and `outcome`. Usage and binding errors use stderr.

| Exit | Outcome |
|---|---|
| 0 | `joined` |
| 2 | Usage or binding refusal |
| 3 | `ci_red` |
| 4 | `failed` |
| 5 | `fix_rounds_exhausted` |
| 6 | `not_saved` or receipt output error |
| 7 | `invalid` |

The supervisor lock spans admission, checkpoint replay and execution. CI and train admission require the configured providers to support the [exact tuple contract](batch-step-runner-actions.md).
