# Windows Python popup evidence

The workstation operator retains the approved WER dumps and existing service, ancestry and workload logs. Use bounded, redacted derivatives in the bundle and keep the originals and evidence IDs in private storage.

## Reproduce and replay

1. Reproduce the popup with the triggering workload and WER collection active. Record the workload version, argv fingerprint, invocation count, UTC observation window and matching Python popup count.
2. Match each popup to its dump by process identity, fault time, module and exception code. Trace the process lifetime and parents in the existing ancestry logs. Check the service logs for whether the same process was repeatedly targeted around the three-second cadence or went through normal teardown.
3. Once the evidence supports a correction, validate a dry control. With operator authorization, snapshot the prior configuration and apply the smallest reversible change. Replay the identical workload with WER collection active for at least the original invocation count and duration. Restore the snapshot if the workload fails, service health regresses or a matching popup recurs. New process auditing requires separate approval.

## Bundle schema 1

Use UTC RFC 3339 timestamps and opaque evidence IDs. Each JSON file can be up to 1 MiB. The bundle contains `manifest.json` with `schema: 1` and these fields.

| Field | Required contents |
| --- | --- |
| `baseline`, `replay` | `workload` with `id`, `version` and exact `argv_sha256` of the same agreed argv encoding. Each observation has `window` with `start` and `end`, positive `invocations`, `completed`, `observation_complete`, `collection_evidence_id` for continuous WER collection, and `matching_popups`. The replay starts after the baseline and completes with zero matching popups. |
| `popups` | One row per baseline matching Python popup, with `evidence_id`, `fault`, the triggering `invocation` window, and `service` with `evidence_id` and an `outcome` of `repeated_targeting`, `normal_teardown` or `no_repeated_targeting`. Leave unresolved service evidence pending. |
| `dumps` | Matching WER rows with `evidence_id` and `fault`. In both sources a fault has `process` (`pid`, `started_at`), fault time `at`, executable basename `image`, module basename `module`, and numeric `exception_code`. Use the correlated fault instant from the original records. |
| `ancestry` | Rows from existing logs with `evidence_id`, `complete`, and `chain` ordered from the faulting process through its parents to the observed root. Each entry has `process`, `image`, `ended_at` (null if observed alive at the relevant instant), and `role` (`opencode_serve` when the logs establish that role, otherwise `other`). |
| `change` | `configuration_id` and `rollback_verification_id` link the reversible change and tested rollback. |
| `comparison` | The A14 summary `file` relative to the bundle and the `sha256` of its exact bytes. |

The A14 summary has `schema: 1`, an `evidence_id`, and `baseline` and `intervention` objects. Each gives the `cohort`, `revision`, seven-day UTC `window`, positive `monitored_workloads`, `browser_popups` and `python_popups`. Its `coverage` gives evidence IDs for `workload`, `process` and `popups` plus a `missing_intervals` array of windows. Include a `process_groups` array with the same distinct `group` names in both weeks, each with `creations` and `creations_per_hour` (divide by 168 for a complete week, within 0.000001 per hour). Gaps leave comparison acceptance pending.

## Validate the exported bundle

```sh
plangraph evidence windows-popup-check BUNDLE_DIR
```

The command reads regular files inside the bundle and prints a JSON receipt. Supply the manifest and A14 comparison as JSON files. The YAML front matter used by evidence articles is a separate input format. Exit 0 requires verified workload and comparison sections. Exit 1 includes a reason code for each pending section and preserves any independently verified section. Exit 2 indicates invalid command arguments. Attach the receipt and the live `windows_python_popup_trigger_replay` check to the item. The offline receipt checks the supplied evidence for consistency. The workstation operator verifies the private originals and authorizes any live change.
