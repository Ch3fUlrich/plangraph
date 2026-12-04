# LAND-PARALLEL-TRAINS-EXPERIMENT

- plan_source. Keeper item `plangraph:LAND-PARALLEL-TRAINS-EXPERIMENT`, controller show JSON SHA-256 3149be733488b3ce006789b09d66f246aff95e1d8bbe31d59812e271ba1ebaff.
- base commit. 34510e88476fddb3ad4bd8837b6bd8a774a6257f
- card SHA-256. 91a521cd12d1537b52d5ac1c66050d29cf6371f60c84f8120b2c724a81235e9e
- tree SHA-256. 800d94c74cf84d4b1fcef4d334968b7d7e04c88b2657155b3b0fdfce9a68eda9
- evidence_after_deploy. Capture two adjacent three-day windows and archive the report, its pinned input files and at least one positive-duration overlap between CI attempts on distinct trains during the trial.

## Objective

Report parallel-train throughput, CI attempts per landed batch and red trains for the trial and preceding three days.

## Decision sources

- D-6774 defines the trial and comparison (routing `router/DECISIONS.md:127`). Rule 3.74 calls for item throughput as the primary measure, with batch throughput also visible (routing `router/DECISIONS.md:138`). The pinned CLI reports stage critical paths (`rust/plangraph-cli/src/land/timeline.rs::report`).
- Add an explicit read-only experiment input to `plangraph land-timeline report`. Use `--experiment-end YYYY-MM-DD` (exclusive UTC midnight) and `--facts FILE` together. The capture has `repository`, `coverage_start_ms`, `coverage_end_ms`, `ci_attempts` and `landings`. Each CI row has `head`, numeric `run_id` and `attempt`, `started_at_ms`, `ended_at_ms`, `conclusion`, and optional numeric `full_train_pr`. Include every completed test-bearing attempt of the repository’s tests workflow. Exclude the no-test events classified by `tools/merge_batch_util.py::non_test_tests_run`. Set `full_train_pr` only when the event identifies a full train run; use the exact-head attempt rules of `rust/plangraph-cli/src/landing_ci.rs::import` and the trigger conditions in `.github/workflows/tests.yml:6`. Include attempts for trains that never landed. Each landing row has numeric `train_pr`, `head`, `merge_sha`, `landed_at_ms` and `parts`. Each part has numeric `batch_pr` and qualified `item_keys`. Derive landings from the verified train and included parts using `src/plangraph/keeper/store_merge_locks.py::_landing_data` and `tools/merge_batch_land.py::settle_train`.
- The attended experiment operator supplies one immutable capture with complete coverage of both windows, including overlapping attempts that began outside the window. The capture uses existing CI and landing evidence. Job-grain timeline rows lack attempt identity and included parts (`rust/plangraph-cli/src/land/timeline.rs::Stage` and `rust/plangraph-cli/src/land/timeline.rs::ci_stages`). Leave the stage ledger and its legacy report compatible.
- Compute baseline and trial as adjacent half-open 72-hour UTC windows. Attribute each landing by verified merge time, deduplicate identical landing facts by repository, train PR and merge SHA, and count unique landed batch PRs and qualified item keys per window. Divide by 72 for hourly rates. Count completed test-bearing CI attempts by end time, deduplicated by repository, run ID and attempt. Divide that count by landed batches in the same window and render a missing ratio when the denominator is zero. For each UTC day count distinct train PRs with at least one failed, timed-out or action-required full attempt, including trains that later land. Cancelled attempts contribute to the completed-attempt count. Calculate overlap from a positive intersection of two full-train intervals on different train PRs clipped to the trial and return the pair and clipped interval. Identical retries may collapse. Refuse contradictory duplicate identities, reversed or missing timestamps, malformed IDs, unrecognized conclusions and insufficient declared coverage.

## State and ownership

- The capture is owned by the attended operator. The report reads it once and publishes only stdout after validating the whole file. A refusal or interruption writes no report file and leaves the input and current stage ledger intact. Validation failures name the missing field or contradictory identity. Existing `record` and `report --last N` still use `rust/plangraph-cli/src/land/timeline.rs::append` and `rust/plangraph-cli/src/land/timeline.rs::load`.

## Call paths

- `rust/plangraph-cli/src/main.rs:76` dispatches to `rust/plangraph-cli/src/land/timeline.rs::run`. Extend only its report path to read the fixed experiment capture and render both windows, raw counts and denominators, six daily red counts, and the overlap evidence. Refuse a partial flag pair and combining the experiment flags with `--last`. Existing report and stage recording remain available through the same dispatch.
- The new read-only capture procedure in `docs/landing-train-experiment.md` specifies run and journal source fields, the included set, coverage and archival. Use the same report entry point for fixture and live evidence.

## Reuse

- Follow the existing UTC day convention from `rust/plangraph-cli/src/landing_report.rs::run` and use the crate’s existing chrono and serde dependencies. Reuse the recorded landing identity and existing verified CI evidence. Add no database, background job or second source of truth.

## Tests

- `experiment_report_counts_batches_items_attempts_and_red_trains_in_adjacent_windows` drives the compiled CLI with capture rows at both boundaries, multiple jobs represented by one run attempt, retry attempts, a repeated item key in two batches, a failed train that never lands, a cancelled attempt and overlapping intervals. Assert exact counts, 72-hour denominators, UTC daily buckets and the intersecting interval. The base command cannot produce the experiment report.
- `experiment_report_refuses_incomplete_or_conflicting_capture` drives the same CLI with incomplete window coverage, missing merge evidence, conflicting run identity and reversed timestamps. Assert nonzero exit and no metric lines. The base does not parse or validate a capture.
- `experiment_report_shows_empty_denominator_and_no_overlap` supplies complete empty baseline coverage and touching trial intervals. Assert an unavailable baseline ratio and no overlap proof. The base has no matching report fields.

## Non-goals

Driver admission and rollout, automatic experiment capture, Keeper schema changes and altering landing authority are outside this report slice. The operator owns the decision about retaining the trial policy.

## Acceptance

`cargo test --offline --locked --manifest-path rust/Cargo.toml -p plangraph-cli --test land_timeline_experiment`

All three named CLI tests must run and pass. Live acceptance requires the captured overlap and both three-day reports. The card uses the repository estimator for the pinned context pack and the spec files. The attended design review owns the private acceptance check.
