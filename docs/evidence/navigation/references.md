# Navigation benchmark reference rubric

Scorer material from the 3 December 2026 phase-one pilot, source `db94bf8ae`.
Resolve these symbols at the benchmark checkout before scoring. Line numbers
and the set of production paths can move. Give credit for additional paths
verified in that checkout and log the rubric adjustment before comparing arms.

| ID | Required findings from the pilot reference |
| --- | --- |
| Q01 | `plangraph-cli` feeder `Launch::release` and `release_pending`, `adapters.rs` release methods and the Keeper `release` verb, receipt and workflow call sites including `release_held`, Keeper `store_verbs.py` and `cli_verbs.py`. |
| Q02 | `worker-core/fast_check_stamp.rs` publish, green-check, receipt, and note helpers and `worktree.rs` path. Writers in `plangraph-cli` fast checks and `pg-spawnd/step_runner_shell.rs`. Review, native writer, disk hygiene, and pre-push receipt readers. |
| Q03 | `worker-core/review_split.rs::parse_verdict_text`, `pg-spawnd/native_writer_review.rs` review and recorded verdict paths, CLI review and `pre_review.rs` consumers, seat split and `pg-seat-evidence`, Python `review/verdict.py::parse_verdict` and `tools/seat_verdict.py::parse_verdict`. Identify delegation by tracing calls. |
| Q04 | `worker-core/slots/policy.rs` `room_for`, `decide`, and `writer_capacity`, feeder `writer_limit` and `admit`, `pg-spawnd/placement_admission.rs`, host validation, `slots` re-export. |
| Q05 | `tools/merge_batch_land.py` `settle_train` and landing path lead to `prepare_landing_docs`. CLI `land-train fold-docs` dispatches through `land/cli.rs` to `land/docs_fold.rs`. |
| Q06 | `plangraph-cli` feeder `sources.rs::facts` reads the marker and passes it to `finish_facts`. |
| Q07 | Python `spawner/run_watchdog_limits.py` ordinary 90-minute limit and leg thresholds, `run_watchdog.py` decision, plus Rust `pg-spawnd/reconcile_store.rs` deadline and `reconcile_watch.rs` kill path. |
| Q08 | Keeper `store_merge_locks.py` `land` and `_land` stage arm leading to `_landing_timing`. Callers in pre-push, `merge_batch_build.py`, CLI landing CI and review, and the spawnd native stage and step runner. |
| Q09 | `.github/workflows/tests.yml` `rust` archives and uploads. `rust-test` downloads and consumes it. Check the current archive-run and extraction commands because those changed after the first pilot. |
| Q10 | `worker-core/main_target.rs::sweep_owned` applies a one-hour window and `idle_targets.rs::sweep` applies a 24-hour window. Trace their callers. Host capacity idle logic serves a different purpose. |

The pilot reported plain text search at 33 calls, 62,740 capped output
characters, and 7 of 10 complete. The second arm used a regex prototype plus
text search and reported 29 calls, 45,736 capped output characters, and 10 of
10 complete. Both arms came from one agent. Prior exposure particularly
affected Q02, Q07, Q08, and Q10 in the second arm. Q07 and Q08 were explicitly
marked as leaks in the pilot table. Every second-arm result is dependent on
the first arm. Source was the coordinator's `navigation-test-20261203.md`,
sections “Numbers per question”, “Reference answers”, and “Limits of this
test”. Raw transcripts, tokens, and elapsed timings were unavailable.
