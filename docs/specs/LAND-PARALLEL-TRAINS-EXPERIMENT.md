# LAND-PARALLEL-TRAINS-EXPERIMENT

- plan_source. Keeper item `plangraph:LAND-PARALLEL-TRAINS-EXPERIMENT`, controller show JSON SHA-256 3149be733488b3ce006789b09d66f246aff95e1d8bbe31d59812e271ba1ebaff. Live prerequisites are plangraph:LAND-PARALLEL-TRAINS-COMBINE and plangraph:LAND-PARALLEL-TRAINS-DRIVER-LAND-FIRST; the report and fixtures are independently testable.
- base commit. b8ad837be3d79e4bb41a7edc2548ef80a4538d60
- card SHA-256. 6b9b54e5e4934c1d8770e0db76fb69ae8459e4953adb7c6c9c56745c3a874c75
- tree SHA-256. 0d2c0d583dd6b4c640b6f10498f136ea15a3cda0e3882347cea217767b2f4603
- evidence_after_deploy. Once both live prerequisites and the trial are authorized, capture adjacent three-day windows with a positive overlap between exact full CI attempts on distinct train PRs. Archive the immutable facts, their CI and landing provenance and the report.

## Objective

Report parallel-train throughput, CI attempts per landed batch and red trains for the trial and preceding three days.

## Decision sources

- D-6774 defines the trial and comparison (routing `router/DECISIONS.md:127`). Rule 3.74 makes item throughput primary and retains batch throughput (routing `router/DECISIONS.md:138`). D-7133 governs full CI at the merge candidate (routing `router/DECISIONS.md:187`). The report does not schedule CI or decide whether to retain the experiment.
- The input to `report --experiment-end YYYY-MM-DD --facts FILE` is an immutable capture owned by attended. The date is an exclusive UTC midnight. The capture contains `repository`, `coverage_start_ms`, `coverage_end_ms`, `ci_attempts` and `landings`. Declare complete source coverage for two adjacent half-open 72-hour windows. Retain completed test-bearing attempts ending in either window and those that can establish an overlap within the trial. Job-grain rows at `rust/plangraph-cli/src/land/timeline.rs::Stage` and `rust/plangraph-cli/src/land/timeline.rs::ci_stages` lack attempt and included-item identity.
- Each CI fact carries the exact Tests workflow repository, positive `run_id` and `attempt`, full `head`, `started_at_ms`, `ended_at_ms`, required `conclusion` and the selector facts. Preserve the exact attempt's `event`, `base_ref`, `head_ref` and `labels` and the selected boolean `full_selected` from the workflow. Use `rust/plangraph-cli/src/landing_ci.rs::import` for exact-attempt evidence, `.github/workflows/tests.yml:59` for selector inputs and outputs, and `tools/merge_batch_util.py::non_test_tests_run` to exclude no-test draft and metadata runs. If the selector's output must be reconstructed, evaluate the same pinned `tools/ci_select.py::full_run_required` for the captured attempt event and archive its source revision. The Rust report consumes the selector result without a duplicate predicate.
- `tools/ci_select.py::full_run_required` selects full CI for manual dispatch and for PRs targeting main with `TRAIN_PREFIX` on the head ref or `FULL_LABEL` present without `PART_LABEL`. The prefix branch suffices regardless of the part label. Set normalized `full_train_pr` only for a `pull_request` targeting main with `full_selected` and a unique positive PR number bound by the capture to a train registered at that repository and exact head. Capture the event's PR and the registered train identity and head, including trains that never land. Validate the binding on any row claiming `full_train_pr`. A full manual dispatch or an eligible full label on an unregistered PR contributes to the test-attempt denominator only. The current labels and live branch head do not establish historical membership.
- Each landing has numeric `train_pr`, full `head` and `merge_sha`, verified `landed_at_ms` and the actual included parts, each with numeric `batch_pr` and qualified `item_keys`. Reuse the verified journal and included set at `src/plangraph/keeper/store_merge_locks.py::_landing_data` and `tools/merge_batch_land.py::settle_train`. A train that did not land contributes eligible attempts without a landing row.
- Attribute landings by verified merge time, deduplicate identical rows by repository, train PR and merge SHA, and count distinct batch PRs and item keys in each window. Divide by 72 for hourly rates. Count attempts by end time and deduplicate by repository, run ID and attempt. Divide by the landed batch count of that window and render unavailable when it is zero. Daily UTC red counts use distinct full train PRs whose failure, timed-out or action-required attempt ended on that day, including trains that later land. Cancellation counts toward completed attempts. Return the first positive intersection of two intervals on different full train PRs clipped to the trial, ordered by clipped start, clipped end and canonical attempt IDs. Touching endpoints and same-PR pairs supply no proof.

## State and ownership

- Read and validate the entire capture before printing metrics. Refuse incomplete coverage, zero or malformed IDs, invalid full lowercase SHA fields, missing or reversed timestamps, unrecognized conclusions, missing verified merge fields and mismatched or contradictory identities. Name the offending field or row identity. The capture and ordinary stage ledger remain byte-identical across successes and refusals.
- Preserve the existing stage schema, `rust/plangraph-cli/src/land/timeline.rs::append`, `rust/plangraph-cli/src/land/timeline.rs::load` and ordinary `report --last N` behavior. The experiment branch skips the stage ledger. Document the capture schema, verified attempt and landing provenance, coverage and archival in `docs/landing-train-experiment.md`. The same report consumes fixtures and the archived live capture.

## Call paths

- `rust/plangraph-cli/src/main.rs:76` dispatches to `rust/plangraph-cli/src/land/timeline.rs::run`. Enter the experiment branch of the existing `report` subcommand only with the flag pair. Refuse a partial pair, duplicate experiment flag or `--last` alongside either experiment flag. Ordinary report and record keep the existing dispatch and output.
- In `timeline.rs` declare `#[path = "experiment.rs"] mod experiment;`. In `experiment.rs` declare `#[cfg(test)] #[path = "experiment_tests.rs"] mod tests;`. The experiment branch calls `experiment::report` with the parsed date and capture path, and prints lines only after it returns success. Cargo discovers the separate binary integration target by its file name; that target uses the checked-in fixture and mutated temporary copies.

## Reuse

- Port the existing `rust/plangraph-cli/src/land/experiment.rs` and companion tests from 9d914eaec. The module at bdc7ec7ac has the same blob. Extend its `measure`, `compare` and `render` for typed attempt and landing facts. This replaces the old stage-only experiment estimates, including head-based grouping and inferred item totals. Use the one `experiment::report` entry through `land-timeline report`. Port the prior comparison and empty-report tests to the same module. The pinned base lacks both files.
- Use the UTC convention at `rust/plangraph-cli/src/landing_report.rs::run` and keep the existing bottleneck report at `rust/plangraph-cli/src/land/timeline.rs::report`. The capture uses recorded evidence. The report requires no new collector, database or Keeper schema.

## Tests

The first acceptance command selects the five cases that run `CARGO_BIN_EXE_plangraph` through `land-timeline report`; the second selects the two module cases and the existing timeline tests.

| Named test | Entry point and required result |
| --- | --- |
| `experiment_report_counts_batches_items_attempts_and_red_trains_in_adjacent_windows` | Drive the binary with the scoped JSON fixture. Cover both UTC boundaries, reruns separate from job count, repeated item keys, cancellation, a failed train with no landing and a failed attempt for a train landing in the same window. Two failures of that train on one day count once. Two distinct full train PR intervals cross the trial start. Assert exact PR/run/attempt identities and a positive overlap clipped to the trial. Include a same-PR overlap within the trial and a different-PR overlap wholly outside it. Assert raw counts, rate denominators and daily red buckets. |
| `experiment_report_refuses_incomplete_or_conflicting_capture` | Drive the binary with each missing-flag direction, `--last` alongside the pair, duplicate flags, bad date, incomplete coverage, missing or reversed timestamps, malformed IDs, unrecognized conclusions, missing merge evidence, mismatched train binding and conflicting run ID/attempt. For each case assert nonzero exit, diagnostic naming the flag, field or identity, no metrics, and unchanged capture and stage ledger bytes. |
| `experiment_report_shows_empty_denominator_and_no_overlap` | Drive the binary with empty but complete baseline coverage and three separate captures containing only touching cross-PR intervals, an intersecting same-PR pair, or a cross-PR overlap outside the trial. Assert the unavailable baseline ratio and no overlap evidence in each capture. |
| `experiment_report_uses_bound_production_selector_facts` | Drive the binary with captured selector results for a train prefix targeting main with the part label, label-only full with and without train registration, `ci-full` on a regular part, a manual full dispatch without PR identity, and a PR targeting another branch. Assert only bound full train PRs contribute to red/overlap metrics; all other eligible Tests attempts contribute to the attempt count. |
| `legacy_report_last_preserves_stage_bottleneck_output` | Record ordinary fixture stage rows and drive the binary with `report --last 1`. Assert the existing one-train bottleneck, critical path, idle time and summary output without experiment lines. This preservation fixture passes on the base. |
| `the_three_numbers_are_measured_per_window_and_compared_with_the_window_before` | Port the prior `compare` test to typed facts. Check date boundary placement, deduplication, exact counts and rates before render. |
| `an_empty_capture_reports_unavailable_ratio_and_no_overlap` | Extend the prior empty-ledger fixture through `compare` and `render`. Assert zero observed counts and unavailable ratio/overlap evidence. |

## Non-goals

Driver implementation, trial execution, automatic capture, Keeper schema changes and production landing authority are outside this report slice.

## Acceptance

`cargo test --offline --locked --manifest-path rust/Cargo.toml -p plangraph-cli --test land_timeline_experiment && cargo test --offline --locked --manifest-path rust/Cargo.toml -p plangraph-cli --lib land::timeline`

Run the five named binary cases, the two ported measurement cases and the existing timeline tests. Verify the two-window and overlap evidence after the live prerequisites. The card uses the repository context estimator. Attended owns the private acceptance check.
