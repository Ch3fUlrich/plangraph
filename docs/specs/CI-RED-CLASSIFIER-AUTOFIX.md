# CI-RED-CLASSIFIER-AUTOFIX

- plan_source. Keeper `plangraph:CI-RED-CLASSIFIER-AUTOFIX` from the supplied snapshot, verbatim digest UTF-8 SHA-256 `391df8f06dbcc7614eb9ae0e5dab9ca2003d2666c5544abd7a3de062adf8d9ab`. Router-data `125fda33346495bf475fffdbcfb23eaf5be9b849`, `router/docs/decisions-log.md:422` (D-6748 changes priority and confirms the premise) and `router/DECISIONS.md` rule 3.46. No keeper dependencies.
- base commit. `ed105212a98acee19c69b139adee767021a84e7a`.
- card SHA-256. `553c8ff5b1291b1ca27f63814fc13c2502e3cefe5b86cedd5dcee9fb7d890d6a`.
- tree SHA-256. `dd24dfdd191162d1586512cc41126be188071c3e2dc10ffbdb0610ae1ce722c1`.
- evidence_after_deploy. Use one authorized watched same-repository PR and the next ordinary watcher pass. Bind the report, red job listing, log excerpt, fix task and delivery to repository, head, workflow run ID, attempt, job ID and evidence digests. Retain the resulting head and trailer only if the repair is exercised. No skipped canary checks.

## Objective

Classify each observed red CI job and route its exact failure evidence through the existing fix path with one bounded mechanical repair when eligible.

## Decision sources

- Use GitHub repository/head/run/attempt/job identities from the API and bounded scrubbed job output. Explicit job family and recognized step diagnostics authorize fmt or machine-applicable Clippy only. Use classes fmt, clippy, file-size, missing-trailer, missing-module, flake, code, infrastructure, configuration and unknown, with mixed at run level. Missing/truncated/conflicting diagnostics and unmapped Cargo workspaces route to a writer without automatic mutation (`github.rs::Github`, `logs.rs::failures`, `scan.rs::scan_with_owner` under `rust/plangraph-cli/src/ci_watch`).
- Start from the earlier implementation from batch 158 round 15 at head `40e4cf0aa03b9e6bb05300a4c1ce1224534c041f`, identified by that commit's Plan-Item trailer. Reuse its classifier, repair and reporting contracts within the tree. Integrate them at the base's split scan boundary. The candidate head is source material outside the bound base and has no design-acceptance claim here.
- A known flake is an exact deployed FLAKE mapping or an already corroborated artifact for the same failing job, test and attempt. Follow the existing flake rerun and lesson paths. A mixed run still produces an ordinary fix for each other actionable failure (`scan.rs::scan_with_owner`, `flake_artifact/mod.rs::observe`). Superseded red runs found in the bounded scan contribute classifications and a skipped-delivery reason. Only the currently actionable red head can dispatch a writer or publish a repair. Read jobs from the selected attempt's jobs endpoint. Carry an explicit unknown observation if that endpoint or an exact job log is unavailable.

## State and ownership

- Preserve the current private locked watcher state. Key job observations by repository, head, run, attempt and job ID. Key one actionable keeper fix task or batch-owner brief by repository, PR/ref and failing SHA. Store its job details by stable job name and test ID, with one workflow fallback if job enumeration fails. An updated attempt replaces the current job details while the per-attempt ledger retains history. Preserve old rows as unknown-class rows and keep their stored keeper keys eligible for the current cancellation/delivery logic. Persist classification and a bounded excerpt before delivery. Add a red ledger export with fix rounds per head/class, red runs missing a class, and active non-flake red heads missing a tracked fix task or batch delivery (`mod.rs::Task`, `mod.rs::update_tasks`, `scan.rs::store_task`, `sweep.rs::sweep`).
- Persist a repair reservation per repository, head and class before starting the disposable repair, and mark the generated head for that same class to prevent a repair loop. Lost acknowledgements are reconciled by reading the actual branch tip and commit trailer. Ambiguity, refusal or expiry falls back to the normal fix lane. Keep dry run and report read-only. Close or settle a superseded fix through the existing sweep. The ordinary delivery owns the fix task on every currently actionable non-flake red head, including mechanical cases, and must check the pinned head before any writer work (`scan.rs::scan_and_sweep`, `sweep.rs::sweep`, `main_freeze_gh.rs::route_or_define`).
- On explicitly enabled repair, re-read the PR, same attempt and failed job and confirm same repository/current head. Use the earlier lane's isolated no-network job with no user config, push access or repository hooks visible to the fixing command. Stage and inspect only the resulting text changes from the trusted side. Reject protected, untracked, binary and over-limit changes. Use the existing commit gate, a conditional branch update from the verified base, and a Hand-Edit trailer naming the numeric failed job. The watcher keeps normal push hooks. On unavailable isolation or failed validation, keep the fix task. This scope uses existing gate ownership (`tools/ci_commit_gate.py::GATE_PATHS`, `tools/ci_commit_gate.py::check`).

## Call paths

- The supplied watcher invocation classifies as part of its ordinary scan. `--autofix` opts an authorized watcher into mechanical repairs, `--report` reads local counters, and `--dry-run` has no effects. The same records supply keeper definitions, the batch-owned writer delivery, and the main-freeze fix branch. Carry job ID, stable class, run/attempt and scrubbed excerpt to each path. Preserve exact failed-attempt job selection and the main-freeze recovery budget (`mod.rs::run`, `keeper.rs::definition`, `batch_failure.rs::record_failure`, `main_freeze_gh.rs::pass`).

## Reuse

- Keep existing flake admission, rerun reservations, scrub, keeper retry, cancellation and owner-delivery code. Extend the existing scan and task store. Use the candidate classifier once for scan and main-freeze (`scan.rs::scan_with_owner`, `logs.rs::scrub`, `batch_failure.rs::route`).

## Tests

- `watcher_classifies_every_fixture_job_and_passes_evidence_to_each_owner` drives `scan_and_sweep` and the main-freeze adapter with fmt, Clippy, unknown, mixed, missing log and superseded runs. Assert exact class and run/attempt/job pins, owner briefs, one actionable fix task or owner brief per head, one per-PR summary and zero missing classifications.
- `watcher_repairs_one_mechanical_head_and_routes_every_other_failure` drives the watcher repair port with a bare fixture remote and canned tool outcomes. Verify exact branch parent, trailer, no second repair on a later attempt or repair child, and stale/protected/foreign/dry-run negative cases. `watcher_uses_existing_flake_rerun_and_delivery_state` covers the exact-mapping rerun once, mixed unaffected jobs and a lost response with no repeat.
- In the already scoped `scan_class_tests.rs`, exercise `mod.rs::run` with its real argument vector through an isolated child test process. Reuse the fake GitHub commands and temporary Git fixtures. `cli_autofix_requires_explicit_flag` runs the same eligible red input with fresh state first under ordinary invocation, then with `--autofix`. The ordinary run records the class and fix without invoking the repair executor or publishing a ref. The explicit run observes exactly one repair attempt in the disposable fixture.
- `cli_report_prints_ledger_without_effects` seeds contrasting rows, calls `--report` and checks the printed ledger and counters against the seed. Assert byte-identical watcher state and no GitHub, keeper, repair or publishing calls. `cli_dry_run_blocks_effects_with_autofix` uses a repair-eligible input and passes `--dry-run --autofix --keeper`. The output shows the proposed result and the fixture sees no state writes, reservations, reruns, deliveries, repair attempts or ref changes. Review r1 CI-CLI applied.
- The attended reviewer independently drives the built CLI against a fake GitHub listing with alternate IDs, an uncertain repair and a foreign artifact, and saves arrays `CI_JOBS` (red job truth set), `CI_LEDGER` (watcher observations) and `CI_FIXES` (actual delivery evidence). Use the commit SHA string for `head` and numeric `repo_id`, `run`, `attempt` and `job`. Establish `class` and boolean `actionable` for each expected job from the independent fixture, and require the actual ledger to match both fields. Each expected actionable non-flake job must have a matching delivery record with its class and a nonblank excerpt. Exercise omitted and falsely cleared flags, a missing delivery and a forged flake classification. Review r1 CI-DELIVERY and CI-HEAD applied. Cross-check them with the card's literal comparison and the unchanged flake artifact integration test. Bind the input hashes to the review receipt, including the fixture commit count and dry-run state. No test may pass by selecting zero tests.

## Non-goals

- The tests workflow, merge policy, provider routes, FLAKE catalogue and host service activation remain outside the implementation tree.

## Acceptance

1. `cargo test --locked --manifest-path rust/Cargo.toml -p plangraph-cli --lib ci_watch::` must exercise the three watcher cases and the three CLI cases above with no ignored or skipped case. The card's test-list assertion fails when any case is absent. The base lacks the typed class, delivery pins and repair ledger.
2. Run the card's `heldout_check` against the independent inputs described above. It must exit nonzero for a missing artifact, inconsistent identity or unmet evidence requirement.
