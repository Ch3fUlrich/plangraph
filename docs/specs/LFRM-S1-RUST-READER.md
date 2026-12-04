# LFRM-S1-RUST-READER

- plan_source. Keeper item `plangraph:LFRM-S1-RUST-READER`, supplied read-only digest SHA-256 `00e6b3bc57f273b02cbc902d5323f9673b0fc0aed38ad6204963f7a2c4b4a050`.
- base commit. `9125e76afd02a35deeec06bfceb1990139022e57`.
- card SHA-256. `bc5e8115c8589e507d01ea223b32a5c5fc093699b44d4108b56df3c726ace7d0`.
- tree SHA-256. `da2f765ac48f1a8a10b7f098f1027d7a8aa0af38cc1430d54cebc5dcad3bd9aa`.
- evidence_after_deploy. After attended design acceptance and separate rollout authorization, retain the JSON output of `plangraph main-state --repo OWNER/REPO --branch main` for the deployed binary revision, including the observed tip and run attempts (`rust/plangraph-cli/src/land/main_gh.rs:364–405`). Bind any later same-tip recovery evidence to that tip and rerun. Record missing live transitions as pending evidence.

## Objective

Return the main-state answer only after the shared Rust reader verifies both observations of the current tip and its run inventory (`rust/plangraph-cli/src/land/main_state.rs::observe`).

## Decision sources

- The named `land-red-main-state-design-20261121.md`, state v12, SHA-256 `a36b418dedda33701aa4cc90b832d2014194a52695ae17bfc68d74e3f06b172a`, provides D2 (state and bracketed observation, line 27), D4 (final admission read, lines 42–43), D5 (freeze behavior, line 45), and test cases 10 and 14 (lines 75 and 79). D-6585 orders `LFRM-S2-WIRE-PATHS` after this slice. D-6654 closed three sibling keys and recorded both reader and wiring slices open (`router/docs/decisions-log.md:584`, `:515` at routing revision `125fda33346495bf475fffdbcfb23eaf5be9b849`). The shared reader from `7372c1ac5` is already present via `c719af955` (`rust/plangraph-cli/src/land/main_state.rs:1–4`, `:469–503`).
- The first ref read identifies the candidate tip. After the first run inventory and duration reads, re-read the ref immediately before the final inventory. If that read differs from the candidate tip, restart before querying the final inventory. Read the ref again immediately after the final inventory. Accept only if both final ref reads equal the first tip and both inventories agree by run ID and per-run attempt number and status. Compare inventories independently of API ordering. A listed run with no attempts still contributes its ID. The pinned implementation reads the ref twice and its flattened signature drops runs with no attempts (`rust/plangraph-cli/src/land/main_state.rs::pass`, `::signature`).
- Keep the existing source eligibility and matrix decisions. The adapter binds the listing to the requested tip and checks the tree witness for PR runs. Evaluation consumes the final accepted listing with the existing full/fast rules. A stable pending run answers `pending`. On the same tip, a later stable qualifying rerun can answer green. Three moved, inconsistent or partial passes answer `state_unknown` with the last failing read (`rust/plangraph-cli/src/land/main_gh.rs:193–279`, `rust/plangraph-cli/src/land/main_state.rs::evaluate_for`, `::observe`).

## State and ownership

- Keep candidate tip, inventories and duration calculation local to `pass`. A refusal discards the partial pass. `observe` restarts through the existing three-pass loop. Only the accepted pass supplies `Answer.tip` and `Answer.runs`. The existing first-seen ledger compare-and-update still occurs for each candidate tip through `TipLedger::observe` and remains retryable after an interrupted pass. Keep protection checks, ledger locations, persisted formats and refusal labels (`rust/plangraph-cli/src/land/main_state.rs:89–129`, `:405–423`, `:440–503`, `rust/plangraph-cli/src/land/main_gh.rs::FileLedger`).

## Call paths

- `plangraph main-state` and the train CLI go through `main_gh::answer_for`. The CI watcher uses `main_state::observe` directly. Put the invariant in `main_state::pass` so all three use it. `LFRM-S2-WIRE-PATHS` owns the remaining consumer wiring and starts after the reader. D4/D5 remain consumer authority (`rust/plangraph-cli/src/main.rs:98`, `rust/plangraph-cli/src/land/main_gh.rs:385–427`, `rust/plangraph-cli/src/land/cli.rs:254`, `rust/plangraph-cli/src/ci_watch/mod.rs:289`).

## Reuse

- Use the existing `Source`, `TipLedger`, `signature`, `stall_bound`, and `observe` seams. In the integration target, use one scripted `Source` for all three cases. Record each source call and its requested tip for run listings. Supply an in-memory `TipLedger` and a fixed clock, with stable replies in each control. Keep the unit fixture and assertions intact and update the two-read comment in `a_ref_that_moves_between_the_reads_starts_over_and_settles` to describe the restarted pass. Document the bracketed read beside the existing build refusal in `docs/landing-train.md:26–27` (`rust/plangraph-cli/src/land/main_state.rs:405–464`, `rust/plangraph-cli/src/land/main_state_tests.rs:366–453`).
- Update the module overview to say that each pass reads the candidate tip, reads the initial run inventory, then checks the ref immediately before and after the final run inventory. Keep the three-pass retry bound and the return of the answer with its evidence in that overview (`rust/plangraph-cli/src/land/main_state.rs:3–4`, `::pass`, `::observe`). Review r1 L1 applied.

## Tests

Put the three regressions in `rust/plangraph-cli/tests/main_state_ref_bracket.rs`, a Cargo-discovered integration target under the existing test directory. Using a named target lets Cargo report its absence on the pinned base before libtest starts. The target uses the public `plangraph_cli::land::main_state::{observe, Source, TipLedger}` interface and private in-memory fixtures for the call trace and answers (`rust/plangraph-cli/Cargo.toml:1–4`, `rust/plangraph-cli/src/lib.rs:23`, `rust/plangraph-cli/src/land/mod.rs:51–53`, `rust/plangraph-cli/src/land/main_state.rs:405–423`, `:469–503`).

| Test | Required result and base failure |
| --- | --- |
| `final_listing_is_bracketed_by_two_ref_reads` | Record I/O for a stable observation and assert `tip, runs, durations, tip, runs, tip` with the same SHA on the two inventory requests. Then move the tip at the fourth source call and prove no second inventory is requested for the superseded SHA. Cover a move at the final ref read separately and settle on the new tip with fresh evidence. The base lacks the first ref read of the final bracket (`main_state.rs:450–457`). |
| `a_listed_run_without_attempts_restarts_the_observation` | Insert or remove a run without attempts in the final inventory. A later stable observation is required. Change only ordering in a control and assert one pass. Make all three final inventories unstable and assert `state_unknown` with the inventory-change reason. The base signature ignores the identity of a run with no attempts (`main_state.rs:426–437`). |
| `partial_bracket_then_same_tip_rerun_recovers` | Give the opening ref read of the final bracket a transient API error in one pass, then observe the same tip's pending run on a stable pass. Next observe a red attempt and a qualifying same-run rerun that completed green, with stable brackets for each. Assert the exact ordered reads, state, same tip and accepted attempt evidence. The base consumes the final inventory before it would see that ref error (`main_state.rs:450–457`). |

## Non-goals

Consumer wiring, GitHub recovery actions, operator exception grants, protection settings, and changes to the full/fast-generation or job-matrix rules belong to their existing owners (`rust/plangraph-cli/src/land/main_state.rs::evaluate_fast`, `::admit`, `rust/plangraph-cli/src/ci_watch/mod.rs:289`, `docs/landing-train.md:26–27`). Shared `docs/landing-train.md` edits are serial. Land `LAND-PARALLEL-TRAINS-COMBINE` first, then apply this reader paragraph to its resulting guide (`docs/specs/LAND-PARALLEL-TRAINS-COMBINE.tree.tsv:8`).

## Acceptance

Run the card's `check_cmd` on a work host. The baseline command must exit nonzero with Cargo's ``error: no test target named `main_state_ref_bracket` in `plangraph-cli` package`` diagnostic. On the implementation head, require the three named integration tests to pass with zero failures, ignores or filtered cases. Then run the existing libtest cases `a_ref_that_moves_between_the_reads_starts_over_and_settles`, `a_scheduled_run_that_completes_during_the_read_restarts_the_pass` and `green_red_green_on_the_same_commit_reads_green_again_without_a_new_commit` individually. Each requires exit zero and one passed, zero failed and zero ignored (`rust/plangraph-cli/src/land/main_state_tests.rs:441`, `:473`, `:626`). With the new target ported back to the base, its three assertions must exercise the defects stated above. Attended review owns the independent check.

Planning estimate. 18,000 routing tokens. The 24,000-token `LE-CI-FLAKE-ENTRY-REPLAY` estimate covers a multi-entry evidence binding and readiness consumer (`docs/specs/LE-CI-FLAKE-ENTRY-REPLAY.card.yaml:29`). This slice has one shared observation function and one small integration fixture for concurrent ref movements and partial results.
