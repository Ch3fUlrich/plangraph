# LE-BASELINE-REPLAY-BINDS-TEST-SCOPE-AND-ENVIRONMENT

- plan_source. Controller show digest for `plangraph:LE-BASELINE-REPLAY-BINDS-TEST-SCOPE-AND-ENVIRONMENT`, description and done criteria.
- base commit. 5303b2902ab8c834b39aaccd3ba7e3485e4bd309
- card SHA-256. 5d75a43f0580db114ee68e6481ae139f85004825c876d9a1c75ceae62940a8a9
- tree SHA-256. c00a95c33a4340913f859792a96446c9e87a02121532155495b8511f41563480
- evidence_after_deploy. On an authorized work host, capture the failing full affected Rust command, replay it at both pinned revisions on the same host, and attach the three receipts and both output streams to the item.

The card's token field estimates the pinned source and spec text using the repository context-pack estimator.

## Objective

Classify a test failure only after base and candidate run the same recorded suite in equivalent execution contexts. The controller digest's done criteria require the selectors and context to match. The current base-failure verifier replays one pytest node in isolation (`rust/plangraph-cli/src/fast_check_replay.rs:77`, `:108`, `:114`).

## Decision sources

- Use a versioned receipt from the original invocation. Store the exact argv as an ordered array, checkout-relative cwd, full candidate and comparison commits, runner and toolchain identity, OS and architecture, target profile and triple, execution mode, and the effective test-related environment. The Rust affected gate can select multiple packages and adds a wrapper for worker tests (`rust/plangraph-cli/src/fast_check_selector.rs:13`, `:27`, `:32`). Preserving just the failing test name loses this information.
- For the initial Rust affected workflow accept direct Cargo test invocations and the repository's ci-temporal Cargo test wrapper. Resolve executables using the normal tool path. Work from a cleared child environment and reconstruct a fixed allowlist covering Rust toolchain, flags, feature and fixture controls and test scheduling. Record logical target placement and toolchain details. Normalize checkout/cache roots as role-relative values locally. Record resolved executable versions and reject mismatch. Use the same recorded allowlist for capture and both replays, with all other inherited settings absent. Pin the base and candidate first via `land::git::out` with `rev-parse --verify --end-of-options` and a commit type assertion (`rust/plangraph-cli/src/land/git.rs::out`, `rust/plangraph-cli/src/fast_check_replay.rs:58`).
- Require a completed test result and the same full failing identity (package, binary, test name) to call the failure inherited. If the original failure repeats on the candidate and the equivalent base suite passes, emit candidate-only. Emit `inconclusive` with a stable reason for a candidate that does not repeat the recorded failure (`candidate_did_not_repeat`), a different base failure (`base_failed_differently`), absent selected target (`missing_target`), zero tests (`zero_tests`), compilation failure (`compile_failed`), infrastructure or transport failure (`infrastructure_failed`) or a toolchain or context mismatch (`context_mismatch`). Classify using actual harness results. A Cargo package or target selection error is `missing_target`; a selected runnable test that produces zero test cases is `zero_tests`. The existing pytest verifier already requires a named failed node as well as exit status (`rust/plangraph-cli/src/fast_check_replay.rs:125`).

## State and ownership

The capture invocation owns one attempt directory with separate stdout, stderr and atomically published JSON. Replays write their own attempt files under a new directory and preserve the original. Both replays use temporary detached checkouts with fresh, isolated target directories under the same admitted build placement. Release checkout and target ownership on normal completion and refusals. An interrupted attempt has no completed receipt and cannot authorize classification. Use the private atomic writer and the public RAII checkout helper for each pinned revision (`rust/worker-core/src/run/record_io.rs::atomic_write_private`, `rust/plangraph-cli/src/land/git.rs::Checkout`).

## Call paths

- In `rust/plangraph-cli/src/baseline.rs`, declare `#[path = "baseline_test_replay.rs"] mod baseline_test_replay;` and dispatch the two new subcommands from `baseline::run`. This declaration resolves the existing sibling path in the write set (`rust/plangraph-cli/src/baseline.rs:18`, `rust/plangraph-cli/src/lib.rs:3`, `rust/plangraph-cli/src/fast_checks.rs:2`).
- Add `plangraph baseline capture-test --base SHA --out DIR -- COMMAND …`. Its current directory is the committed candidate checkout and becomes the anchor for the full suite command. Refuse dirty input, unresolved pins and unsupported runner shapes. Preserve the command exit after securing the receipt.
- Add `plangraph baseline replay-test --receipt FILE --out DIR`. Resolve both full commits in the same repository, recreate both execution contexts, run the saved argv on each and emit the comparison receipt. The existing top-level baseline dispatch passes arguments to `baseline::run`. Keep its Keeper telemetry delegation for all existing arguments (`rust/plangraph-cli/src/main.rs:179`, `rust/plangraph-cli/src/baseline.rs:18`, `rust/pg-telemetry/src/main.rs:22`).

## Reuse

- Use `crate::land::git::out` for revision and cleanliness checks. Use `crate::land::git::Checkout::new` and `Checkout::path` for detached shared clones and their lifetime. Both are already accessible from the baseline module (`rust/plangraph-cli/src/lib.rs:3`, `:23`, `rust/plangraph-cli/src/land/mod.rs:40`, `rust/plangraph-cli/src/land/git.rs:66`, `:182`).
- Capture the actual Cargo or ci-temporal argv supplied by the invoking affected run. The public `plangraph fast-checks --plan --base REV` command can identify the selected steps, but it prints them for display. Never reconstruct argv by splitting that display. Leave the existing planner and pytest trailer implementation intact. The Rust replay child's cleared environment and allowlist are owned by capture/replay. The private pytest environment helper continues to serve its existing command (`rust/plangraph-cli/src/main.rs:31`, `rust/plangraph-cli/src/fast_checks.rs:233`, `rust/plangraph-cli/src/fast_check_replay.rs:7`, `:114`).

## Tests

- `capture_and_replay_use_the_same_suite_and_context` drives both baseline commands with a fake Cargo fixture that fails only under the full library selection with the recorded fixture environment. Check identical argv and context on both revisions and an inherited result in the persisted report.
- `replay_requires_completed_comparable_test_results` drives the same CLI. Assert candidate-only when the same candidate failure repeats and the base passes. Assert distinct inconclusive reasons for a different base failure, a passing or differently failing candidate, a missing selected package or target, an empty test result, compiler failure before the harness starts, a runner launch or transport failure, and a toolchain or context mismatch. Include launch/transport and compile failures separately, with neither mistaken for a failed test. Run failures on both revisions where either revision can produce the same reason. A missing or incomplete original receipt must return nonzero and publish no comparison. Keep the original files byte-identical across all cases. At the base both new commands delegate to the Keeper-only telemetry argument parser (`rust/plangraph-cli/src/baseline.rs:18`, `rust/pg-telemetry/src/main.rs:22`).


- `capture_refuses_dirty_checkout_unresolved_base_and_unsupported_runner` invokes the real `plangraph baseline capture-test` in three isolated offline fixture cases. Use a committed candidate with an untracked or modified file, a clean candidate with an unresolved `--base`, and a clean candidate with a valid base but argv outside direct Cargo test and the ci-temporal wrapper. Require nonzero exit and the matching stderr reason `dirty_checkout`, `unresolved_base`, or `unsupported_runner`. In each case assert no Cargo subprocess, no completed receipt and an unchanged candidate checkout. This test shares the existing `baseline_test_replay` acceptance target (`rust/plangraph-cli/src/baseline.rs:18`, `rust/plangraph-cli/src/land/git.rs::out`).


- Assert the capture receipt is a JSON object with `schema` equal to integer 1, `base_sha` and `candidate_sha` equal to the full pinned strings, `argv` an ordered array of strings, and `cwd` a repository-relative string. Assert `context` is an object with string fields `runner`, `toolchain`, `os`, `arch`, `profile`, `triple`, `execution_mode` and `target_role`, plus an `env` object mapping strings to strings. Check both invoked command arrays and effective contexts against that record. Assert comparison `classification` is the string `inherited`, `candidate_only` or `inconclusive`, and `reason` is null for a definitive verdict or the specified string for an inconclusive verdict. The `base` and `candidate` observation objects each carry `head_sha` (string), `outcome` (string), `exit_code` (signed integer or null), `test_count` (nonnegative integer or null), and `failed_test` (null or an object with string `package`, `binary` and `test`). Cover equality of the failed identity across the required observations and separate stdout and stderr files. Use the existing exact-node verification and atomic write as the evidence boundary (`rust/plangraph-cli/src/fast_check_replay.rs:125`, `rust/worker-core/src/run/record_io.rs::atomic_write_private`).
- Changed existing tests in the write set: none. Preserve `a_sibling_binary_wins_and_a_missing_one_falls_back_to_the_path_name` in `rust/plangraph-cli/src/baseline.rs:34`. The capture and replay assertions belong to the new integration target.

## Non-goals

Keep the current pytest trailer gate, affected-suite planner and Keeper telemetry contract in their existing roles (`rust/plangraph-cli/src/fast_check_replay.rs:58`, `rust/plangraph-cli/src/fast_check_selector.rs:56`, `rust/pg-telemetry/src/main.rs:22`). The new replay command serves local Rust test failure triage. Hosted CI result and Keeper transitions remain operator-owned.

## Acceptance

Run `cargo test --manifest-path rust/Cargo.toml -p plangraph-cli --test baseline_test_replay`. The paired receipt must bind both full SHAs, the recorded command and the observed outcome per revision. The captured suite case and every incomparable case above must produce the specified classification.
