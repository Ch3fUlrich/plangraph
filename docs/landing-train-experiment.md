# Compare parallel landing trains

Run `plangraph land-timeline report --experiment-end YYYY-MM-DD --facts FILE` against a recorded JSON capture. The date is an exclusive UTC midnight. The trial covers the three days ending at that midnight, and the baseline covers the preceding three days. Each window includes its start and excludes its end.

The report counts distinct landed batch PRs and qualified item keys by verified landing time. It divides both counts by 72 hours. Completed test-bearing CI attempts count by end time, including cancellations and retries. The attempt ratio divides by landed batches and is unavailable when that count is zero. Each UTC day counts distinct full train PRs that had a failure, timeout, or action-required conclusion that day. The report also identifies the earliest positive overlap within the trial between two bound full train PRs.

## Capture format

- `repository` identifies the covered `OWNER/REPO`. `coverage_start_ms` and `coverage_end_ms` declare complete coverage of both windows as integer UTC epoch milliseconds.
- `ci_attempts` contains completed, test-bearing Tests workflow attempts. Each row has `repository`, `run_id`, `attempt`, `head`, `started_at_ms`, `ended_at_ms`, `conclusion`, `event`, `base_ref`, `head_ref`, `labels`, and `full_selected`. Use the exact attempt evidence exposed by `plangraph landing ci-import`. Exclude draft and metadata runs using the capture-time `non_test_tests_run` classification. Preserve the historical selector output. If reconstructing it, use the exact event inputs with the pinned `tools/ci_select.py::full_run_required` and archive that revision.
- `event_pr` is the historical event's PR number when applicable. A bound `full_train_pr` requires a full-selected PR event targeting main and a `registered_train` object with matching `repository`, `train_pr`, and `head`. Preserve exact registration evidence, including unsuccessful trains. Omit `full_train_pr` or set it to null for other attempts, such as manual dispatch.
- `landings` contains `train_pr`, `head`, `merge_sha`, `landed_at_ms`, and `included_parts`. Each included part has `batch_pr` and `item_keys` as `project:item` strings. Capture the verified landing journal and the included set from settlement. All commit IDs are 40 lowercase hexadecimal characters.

Archive the capture, its exact attempt and verified landing provenance, and the report together. Use `land-timeline report --last N` for the ordinary stage-ledger bottleneck report.
