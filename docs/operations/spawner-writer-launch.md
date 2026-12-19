# Launch a writer through the spawner

```sh
plangraph spawn-writer --card card.json --prompt-file brief.txt
```

Use the command from the controller where the host registry enables worker-first
placement. It submits the card and prompt to implement admission and prints the
spawner's receipt. Set the writer kind on the card. Use `--leg LEG` when an
assignment names a routed leg, and `--wait SECONDS` to wait for the admitted run.

The spawner ranks ready worker hosts by available memory above their floor.
It considers the controller after eligible workers are exhausted. The existing
spawner policy owns repository registration, worker readiness and fallback reasons.
An ambiguous remote acknowledgement keeps its original host and run receipt.

## Launch a prepared plan-order part

Run `plangraph launch writer --card FILE --prompt-file FILE` to submit a
prepared writer part. Use `plangraph launch seat` with the same options for
review. The seat card names the source checkout, base and exact head in
`diff_ref`. The launch runs from that checkout, and seat selection excludes
the writer families recorded across the full review range. Both commands
forward the part roster to the spawner. The caller
can supply `--state DIR` and `--parent-session NAME`.
