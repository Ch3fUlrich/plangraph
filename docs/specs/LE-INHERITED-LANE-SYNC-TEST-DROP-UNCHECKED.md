# LE-INHERITED-LANE-SYNC-TEST-DROP-UNCHECKED

- plan_source. Keeper item `plangraph:LE-INHERITED-LANE-SYNC-TEST-DROP-UNCHECKED`, verbatim input digest SHA-256 `3ac3eff1a82821e6c2bd4c188c4c4e917814aabed11e3f084af5c77ccbee73e2`. D-6606, D-6618, D-6623 and D-6624, the handover repository's `router/docs/decisions-log.md:545`, `:546`, `:551` and `:563` at `125fda33346495bf475fffdbcfb23eaf5be9b849`. No keeper dependency is listed. Preserve D-7133 at the handover repository's `router/DECISIONS.md:187` at the same commit; the report is part of train facts and also appears on the remaining GO-REQ path when used.
- base commit. `787fb9945c0306bc2d16f9a4adcd18b0de541172`.
- card SHA-256. `30ad47e5b4c422a0f6e34fac92186ff024b9278a521138527c3a877ad58e90a7`.
- tree SHA-256. `1e69c4eeecebadec4e5cdbf72b242941c14c95c226bf3a9530abd11fe30cbbf2`.
- evidence_after_deploy. Retain the next authorized train's PR facts or GO-REQ, exact frozen base, included part heads, train head, and exact Git object for each reported deletion. Run the advisory command on those objects and compare the rendered report to its JSON. Also retain its matching workflow run and attempt when using a CI artifact. An empty report is recorded explicitly.

## Objective

Report lane-only tests lost between a reviewed part and its train head, with the commit that removed each test, without blocking the push on the advisory.

## Decision sources

- Use the frozen base, exact included part heads and built train head from `tools/merge_batch_util.py::active_train`. A named test is lane-only if present at that part head and absent at the frozen base, and is missing if absent at the train head. Compare names within a source path and follow a detected rename on the same lineage. An intentionally dropped whole part is excluded by the existing active-train filter.
- Reuse `tools/ci_commit_gate.py::_names_at` and `_test_names_from_content` for named formats already supported. For Rust, use a Rust syntax-tree inventory of module-qualified functions with test attributes, including namespaced test attributes. Implement it as a read-only `pg-spawnd test-inventory` subcommand with stdin input, using the existing version and features of the spawner crate’s `syn` dependency. Promote that dependency from `[dev-dependencies]` to `[dependencies]` in `rust/pg-spawnd/Cargo.toml:25`. The `pg-spawnd` package in `rust/Cargo.lock` already lists the same `syn`; the move must pass the locked build without a lockfile edit. Use structured filename-level deletion evidence for the existing unnamed formats, explicitly marked as file evidence. An unavailable inventory is reported explicitly, never as no missing tests.
- To attribute a missing test, follow the ancestry path from the exact part head toward the train head and find the first present-to-absent edge on the final loss lineage. At a train integration merge compare the parent carrying the part, and then follow the train's first-parent spine. If the part-side history has already lost the test after the supplied reviewed head, use that loss commit. A restoration clears an earlier loss. Emit the part PR, part head, path, test name or file-evidence marker, and full removal commit.

## State and ownership

Read only immutable Git objects with the existing gate Git helpers and the same base/head inputs as the ordinary commit check. Record no new authorization state. The advisory has stable ordering and no effect on the existing check exit status. Unreadable Git objects or an unavailable Rust inventory produce an explicit report error. New tests and the existing inherited-sync exception keep their current mandatory check treatment (`tools/ci_commit_gate.py::check`).

## Call paths

Add `ci_commit_gate.py test-drop-report --base BASE --head TRAIN --parts FILE` as an explicit JSON advisory. Have `tools/merge_batch_util.py::go_key_block` append a compact JSON field to the existing train PR facts and GO-REQ. Include an explicit empty result or an unavailable result, and leave the existing GO-KEYS grammar intact. Both callers use that helper in `tools/merge_batch_land.py::render_body` and `::cmd_go_req` (`:81` and `:794`). Restrict the Rust inventory subcommand to reading one source blob from stdin and returning a JSON array of module-qualified name strings. Keep the Git and test-difference policy in the gate. In `--parts FILE` each entry supplies `pr` (positive integer) and `head` (full Git SHA string) from the active part table.

## Reuse

Use `_merge_edit_evidence`, `_test_names_from_content` and pinned revisions from the train's active part table. Build the test-name traversal in `rust/pg-spawnd/src/test_inventory.rs` using `syn::parse_file` and the promoted `syn` dependency (`rust/pg-spawnd/Cargo.toml:28`). Walk file items and inline modules, tracking the module path. Collect each function whose attribute path ends in `test`, then sort and deduplicate the `::`-qualified names. Keep the CRLF/file-read visitor in the private `pg-policy` binary module (`rust/pg-policy/src/main.rs:4`, `rust/pg-policy/src/test_sources.rs:83` through `:87` and `:162` through `:168`). The gate's existing name extractors cover Python, JavaScript and shell (`tools/ci_commit_gate.py:370` through `:385`). Route the inventory through `rust/pg-spawnd/src/main.rs::main` and `rust/pg-spawnd/src/cli.rs::execute`.

## Tests

Place the fixtures in `rust/pg-spawnd/tests/land_test_drop.rs`, where Cargo supplies `CARGO_BIN_EXE_pg-spawnd`. Prepend the directory of that exact executable to each positive subprocess's PATH and verify that resolving `pg-spawnd` selects it. Exercise the real `test-inventory` command directly on a Rust source file and through the advisory. The only fixture without the binary is the explicit unavailable case. A stub or an unavailable result fails the positive Rust assertions.

- `train_reports_lane_only_tests_dropped_by_sync_or_resolution` drives the advisory subprocess against real temporary Git history with a Python case lost in a lane sync and a Rust test lost in a train resolution. Assert each exact removal commit and part head, deterministic output, and unchanged mandatory gate status. The base has no advisory and loses the lane-only case in the inherited-sync comparison.
- `train_facts_show_an_empty_report_for_retained_or_restored_tests` drives the existing train body and GO-REQ harness with retained, restored, renamed, and wholly dropped parts. Require no reported removals for those fixtures and an explicit unavailable marker for malformed input or a missing inventory command.
- `rust_test_inventory_matches_the_cargo_test_harness` runs the real `pg-spawnd test-inventory` on the integration target's own source and compares its exact sorted JSON array of strings to the same target executable's `--list --format terse` test names. Include two inline modules with the same leaf name, one `#[test]` and one `#[tokio::test]` using the existing Cargo feature (`rust/pg-spawnd/Cargo.toml:20`), and assert both qualified names are present. Include an ordinary helper with test-like text and assert its name is absent. The test requires successful inventory and harness subprocesses and a nonempty harness listing.

- Assert the same compact JSON object in the CLI response and the train facts. Use `status` (string, `ok` or `unavailable`), `drops` (array), and `error` (null on success or a string on unavailability). Each drop has `part_pr` (positive integer), `part_head`, `path` and `removal_commit` (strings, with full Git SHAs for the head and commit), `test_name` (string for named evidence or null), and `file_evidence` (boolean, true for filename-only evidence). A complete report with no removals has `status: "ok"`, `drops: []` and `error: null`. An unavailable result carries its diagnostic and must not be accepted as a complete empty report. Label the compact JSON field `TEST-DROP` in PR facts and GO-REQ.
- Update the whole-output assertion in `rust/plangraph-cli/tests/landing_report.rs::go_request_includes_the_keeper_timeline_before_the_plan_block` (`:266` through `:271`) to include the advisory from the fixture, preserving GO-KEYS and timeline placement. The GO assertions in `tests/test_merge_batch_land.py:698`, `:721`, `:732` and `:743` match retained key-list substrings. Keep those assertions and the existing mandatory commit-gate tests intact.

## Non-goals

No mandatory refusal for this advisory, change to base-test protection, per-PR GO requirement, or inference of a counted review from Git ancestry (`tools/ci_commit_gate.py::check`, rule 3.124).

## Acceptance

Attended 0810 permits acceptance of this docs-only spec with `tools/ci_commit_gate.py` in the planned implementation write set. The implementation prerequisite is a current router Gate-Edit approval scoped to this item, `tools/ci_commit_gate.py`, and the exact code head when that head is submitted for approval (`tools/ci_commit_gate.py:98`, `:592`). D-6606 applies to `LSBD-S4-RESOLUTION-GATES` on the historical batch68 lane (`router/docs/decisions-log.md:563` at the pinned decision commit).

Run the named tests, including the inventory parity fixture, through the card command. Run the immutable commit gate suite in the held-out check. Independently give the candidate a sealed Git fixture with an added test, a subsequent test loss, and a second retained test. Use `git show` to establish the expected source name and deletion SHA, then require the advisory JSON and PR facts to carry exactly that pair and the gate exit to match the base. Missing or extra rows, a different deletion commit, or a hidden incomplete result fails.

The independent check `advisory_matches_the_sealed_git_history` runs the advisory command,
the existing commit gate and the train fact renderer against those objects. It runs
`git show PART:PATH` and `git show DROP:PATH` to establish the expected loss independently
of the candidate inventory. A missing fixture or advisory response fails the check.
