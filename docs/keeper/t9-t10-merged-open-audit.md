# Train 9 and 10 merged-open audit

The audit used a Git archive of plangraph main at
`b6d89e5e75f81b3539e16e5a8fc0baba5d58b160`. Its train 9 GO reference
`d670cc7091a8d27a0f9c73acb0ec031a545f3a` resolves locally. The Keeper reader
could not load the current item definitions or the D-6829 record. Where a
criterion could not be reconstructed from the repository, the row stays
skipped. Tests and lane trailers alone do not establish train delivery.

```text
SKIPPED BATCH-SIZE-HEURISTIC | rust/plangraph-cli/src/batch_size.rs and batch_size_tests.rs are present. The main test and current Keeper clauses remain unverified.
SKIPPED KEEPER-ALERTS-TABLE-ON-RAISE-CLEAR | Commit 600f2bafe adds the alert table. Raise, clear, and backfill verification against the current criteria is missing.
SKIPPED LE-CODING-VM-DISK-GUARD | tests/test_admission_overflow.py::test_healthy_work_drive_cannot_mask_another_filesystem_below_floor passed on main. Cleanup before refusal and persisted alarms still need verification.
SKIPPED LE-MERGE-SUBJECT-WITHOUT-PR-NUMBER | tests/test_keeper_close_merged_review_fixes.py::test_subjectless_merge_closes_via_go_row_pr_and_head and ::test_a_title_with_an_earlier_reference_closes_on_the_trailing_pr passed on main. The landing command's subject requirement and the current Keeper clauses remain unverified.
SKIPPED LE-MERGED-UNIT-NEVER-DEPLOYED | tests/test_keeper_close_merged_review_fixes.py::test_shipped_unit_without_deploy_proof_stays_open_and_alerts and ::test_unit_closes_once_every_named_host_reports_active passed on main. Live install evidence and current criteria remain unverified.
SKIPPED LE-REVIEW-CODEX-LEG-LEAVES-HUNG-TEST-PROCESSES | The lesson requires process-group cleanup, bounded review commands, stale-process alerting, and cleanup of the original processes. The live cleanup has no readback in this audit.
DONE REPLAN-B25-STRAY-GIT-GUARD-ATTRIBUTION | tests/_stray_git_guard.py, tests/test_settings_root_search.py | test_two_workers_attribute_a_private_temp_leak_to_its_owner, test_a_shared_directory_leak_is_never_attributed_to_a_test_or_removed, test_the_controller_checks_the_shared_root_once_after_the_workers_finish, test_the_controller_also_watches_its_tmpdir_with_a_separate_basetemp passed on main | Worker attribution and controller teardown exercised with pytest fixtures.
SKIPPED ROUND-CAP-REPLAN-JOB | rust/pg-spawnd/src/round_replan.rs and round_replan_ports.rs are present. Main tests for durable replay and the end-to-end port bindings remain unverified.
SKIPPED ROUTER-BATCH-MODE-TOOLS | rust/plangraph-cli/src/router_batch.rs, skills/router-core, and the fleet startup change in 855b9e57b are present. Main CLI tests and the current Keeper clauses remain unverified.
SKIPPED LE-PREPUSH-TESTS-ON-BUSIEST-HOST | The offloaded check path needs a passing main placement test and evidence of the pre-push path's host selection.
SKIPPED REVIEW-CMD | rust/plangraph-cli/tests/review_cmd.rs is present. Parallel verdict and exact-head test execution on main remain unverified.
SKIPPED SKILL-REVIEWER-INTENT-CONTEXT | rust/pg-ctx/tests/brief_templates.rs is present. Main tests for intent and repository context reaching the review entry points remain unverified.
SKIPPED SPAWN-WIN-PARITY | The landed changes cover rendered admission, prompt stdin, and record sharing retries. Native Windows test execution remains unverified.
SKIPPED RUST-HOOKS | tests/test_ci_select_rust_inputs.py::test_pg_hook_repository_inputs_are_explicitly_selected passed on main. The lesson still requires fourteen days of clean shadow data and a clean one-role canary.
SKIPPED SPAWNER-SEAT-DIR | tests/test_seat_artifact.py::test_witnessed_pair passed on main. test_dispatch_hash_is_in_memory[False] hit a read-only Cargo lock, and provider-tag and live artifact verification remain open.
```

The pytest selection reported `1 failed, 39 passed in 3.62s`. The additional
private and shared temp-directory cases reported `2 passed in 0.40s`.
Two independent review seats and routing's restated GO row are pending.
