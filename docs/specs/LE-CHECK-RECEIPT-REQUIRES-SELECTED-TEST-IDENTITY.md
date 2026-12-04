# LE-CHECK-RECEIPT-REQUIRES-SELECTED-TEST-IDENTITY

- plan_source. Controller show digest for `plangraph:LE-CHECK-RECEIPT-REQUIRES-SELECTED-TEST-IDENTITY`, description and done criteria.
- base commit. 5303b2902ab8c834b39aaccd3ba7e3485e4bd309
- card SHA-256. 79a9cc8b054f3a9909b4716613469ccd20e8fbe59be8486855960a5116e28a04
- tree SHA-256. db896a08ea542b30034997809b58a59d272195d387c19c7825a83aa12e326ac2
- evidence_after_deploy. On an authorized review host, attach one admitted receipt with the exact test tuple and one refusal for a zero-match replay of the same head.

The card's token field estimates the pinned source and spec text using the repository context-pack estimator.

## Objective

Require proof that an explicitly selected Rust test ran before the corresponding head is admitted to review. The controller digest describes two zero- or wrong-selection incidents. Existing CLI admission checks the head and green stamp, whose check rows contain label, return code and seconds (`rust/pg-spawnd/src/cli_review.rs:99`, `:109`, `rust/worker-core/src/fast_check_stamp.rs:21`).

## Decision sources

- Use a structured optional `expected_test` object in the review admission request with package, nextest binary ID and exact test name. Resolve the tuple from structured `cargo nextest list --message-format json` in the admitted checkout. Require one runnable exact match. Use the workspace manifest and its explicit `rust/.config/nextest.toml` on both invocations. Apply the same exact package, binary and test filters to `cargo nextest run --profile ci --no-tests=fail --retries 0`. Pass filters as argv, escaping literal filter values. An absent match, sibling package, binary or name, duplicate match or ignored selection refuses before the run (`.github/workflows/tests.yml:730`, `:741`, `:763`).
- Require successful exit plus a fresh nextest report at the attempt's private target path `nextest/ci/junit.xml`. Refuse reports larger than 1 MiB and parse the remaining XML with `roxmltree` 0.21 and DTD processing disabled. Under `testsuites`, require exactly one `testcase` in a suite named with the selected binary ID, with its `classname` and exact test name matching. The package comes from the same non-ambiguous inventory row. Refuse invalid XML, a missing, duplicate or mismatched case, a skipped case and any failure or error case. A report from a different attempt or head cannot satisfy this check. Use the pinned nextest version and CI profile/report convention (`.github/actions/setup-nextest/action.yml:11`, `rust/.config/nextest.toml:17`, `.github/workflows/tests.yml:752`). The report shape follows the [nextest JUnit format](https://nexte.st/docs/machine-readable/junit/#example).

## State and ownership

The admission process owns the receipt and runs both commands in the same isolated, clean review checkout, checked at the requested full head. Bind the receipt to the full head and tuple, and record count, durations, command effects and diagnostics in private admission evidence using the existing atomic writer. A receipt must come from this admission path. Model-supplied text and old green stamps cannot establish the additional evidence. On failure, dry-run or interruption publish no passing witness. On retry reconstruct from the same request and publish a complete new observation. The existing receipt remains the authority for general exact-head fast checks (`rust/pg-spawnd/src/cli_review.rs:99`, `:139`, `rust/pg-spawnd/src/cli_review_binding.rs::Dispatch`, `rust/worker-core/src/run/record_io.rs::atomic_write_private`).

## Call paths

- Keep head binding and receipt validation in `cli_review::prepare`. In `runs::start_prepared`, enforce the new witness for a review request after isolation and before starting the harness. Bind its evidence to the run's existing record. A dry run validates the requested shape and launches no test. Refuse a targeted request if no isolated exact-head checkout is available (`rust/pg-spawnd/src/cli_review.rs:93`, `rust/pg-spawnd/src/runs.rs:180`, `:230`).
- In `review_retry::advance`, enforce the same requirement against the follow-up card and isolated checkout before launch. Use the original request's structured expectation and require the current head. Recheck for a changed checkout and reject a retry which lost the original expectation. Untargeted legacy requests use current eligibility (`rust/pg-spawnd/src/review_retry.rs:346`, `:374`, `rust/pg-spawnd/src/native_writer_review.rs:382`).

## Reuse

Use existing exact-head resolution, preparation and fixture setup from `cli_review::prepare` and its tests. Reuse the nextest package/binary selection used by CI and the existing review worktree. Keep `TESTS:` reports as seat output, whose current reader accepts prose (`rust/pg-spawnd/src/cli_review_tests.rs:14`, `rust/pg-spawnd/src/cli_review.rs:360`, `.github/workflows/tests.yml:763`).

## Tests

- Register `review_check_receipt` and the test-only `review_check_receipt_tests` in the binary crate root. The existing `runs` and `review_retry` modules are registered there (`rust/pg-spawnd/src/main.rs:74`, `:80`). Use ordinary runnable tests in the test module. Add the XML parser to the binary crate dependencies and update the root Rust workspace lockfile (`rust/pg-spawnd/Cargo.toml:11`). Add an explicit Cargo `[[test]]` named `review_check_receipt` with `path = "src/main.rs"` and `test = false` in the existing manifest, which already declares an explicit test target (`rust/pg-spawnd/Cargo.toml:54`, `:55`). Use the default libtest harness. Sharing the binary crate root preserves the tests’ access to the private admission and retry paths. The normal binary test suite still includes these cases. The extra target runs only when Cargo explicitly selects it.
- `review_check_receipt_tests::review_check_receipt_refuses_empty_or_wrong_selection` calls `runs::start_prepared` with an exact-head stamp and fake nextest. Feed zero matches, a lookalike from a wrong package, a sibling binary, a wrong test name, duplicate exact rows and an ignored row. Assert distinct structured reasons, no test-run command for those inventory cases, and no seat launch or passing receipt. For an admitted inventory, feed a skipped case, a failed or error case, a nonzero run exit, malformed XML, and missing, duplicate or wrong-identity report cases. Assert the structured result refusal, no seat launch and no passing receipt even when the fake command exits zero.
- `review_check_receipt_tests::review_check_receipt_binds_native_retry_to_head_and_identity` drives native review retry admission with an exact matching fixture. Assert receipt tuple, count one and pinned SHA. Change the requested head and replay the old witness to assert refusal. Refuse a lost expectation on retry. Exercise a legacy request without a tuple and a dry run, which both avoid the targeted test runner. The base gate accepts a generic green stamp without this tuple or count (`rust/pg-spawnd/src/cli_review.rs:118`, `:139`, `rust/pg-spawnd/src/review_retry.rs:346`).


- In `review_check_receipt_tests::review_check_receipt_refuses_empty_or_wrong_selection`, seed an earlier attempt's private report with a well-formed passing result for the same package, binary and test. Run current fake nextest with a successful inventory and zero exit and have it write no JUnit file. Require `missing_report`, no launch and no passing receipt even for a retry at the same head. Also preseed the current destination through the isolated fixture's path seam before invocation with a passing report from a different head. Reject that collision with `stale_report` before spawning the seat. Keep the original report bytes in both cases. A report that merely matches the test tuple cannot replace current-attempt evidence (`rust/pg-spawnd/src/runs.rs:230`, `rust/pg-spawnd/src/review_retry.rs:374`, `rust/.config/nextest.toml:17`).


- Assert `review_check_receipt` is an object on successful admission. Its `head_sha`, `package`, `binary_id`, and `test_name` are nonempty strings equal to the requested tuple and head. Its `test_count` is integer 1 and `list_ms` and `run_ms` are nonnegative integers. For refusals, use the existing parameter-refusal envelope. Assert integer `code` equals -32602, `data.type` is the string `ParameterRefused`, and `data.exit_code` is integer 2. Assert the string `message` begins with `review_check_receipt_refused: ` followed by the case's stable reason. Use `missing_report` when the current run emitted no report, `stale_report` for a pre-existing report in the current attempt, and `invalid_report` for malformed XML. Verify absence of the success object, the seat launch, and any reuse of the old record after refusal (`rust/pg-spawnd/src/errors.rs::ToolError`, `rust/pg-spawnd/src/errors.rs:39`, `:45`, `:62`, `rust/pg-spawnd/src/runs.rs:180`, `rust/pg-spawnd/src/review_retry.rs:346`).
- Changed existing tests in the write set: none. Keep the existing retry tests in `rust/pg-spawnd/src/review_retry.rs:540`. Put the new assertions in the registered binary test module.

## Non-goals

Keep the push receipt format and legacy review admission behavior for requests that do not specify a targeted witness. The requirement applies to the requested pre-review Rust test, independent of the seat's own test reporting (`rust/worker-core/src/fast_check_stamp.rs:21`, `rust/pg-spawnd/src/cli_review.rs:360`).

## Acceptance

Run the exact command below. Cargo must select the named target and return zero. The check also requires a passing libtest result line for each exact test name, so a missing, skipped or zero-selection case fails acceptance. At the pinned base, Cargo reports the missing `review_check_receipt` target before building or selecting tests. Nextest remains the runner under test and is faked by these fixtures.

```sh
a=review_check_receipt_tests::review_check_receipt_refuses_empty_or_wrong_selection b=review_check_receipt_tests::review_check_receipt_binds_native_retry_to_head_and_identity; result=$(cargo test --manifest-path rust/Cargo.toml -p pg-spawnd --test review_check_receipt -- --exact --format pretty --color never "$a" "$b") && printf '%s\n' "$result" && printf '%s\n' "$result" | grep -Fxq "test $a ... ok" && printf '%s\n' "$result" | grep -Fxq "test $b ... ok"
```
