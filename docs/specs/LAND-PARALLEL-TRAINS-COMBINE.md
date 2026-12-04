# LAND-PARALLEL-TRAINS-COMBINE

- plan_source. Keeper item `plangraph:LAND-PARALLEL-TRAINS-COMBINE`, controller show JSON SHA-256 1ba658a9932624b0894f972bf56d681c92dce2a1a528836d87562b56f7389f61.
- base commit. b8ad837be3d79e4bb41a7edc2548ef80a4538d60
- card SHA-256. 5abba42dcdab5bd35e315e3c98795375d57e72d37bc38157659cc654991bae1c
- tree SHA-256. f206a9aa81a0521cb84c30ff5bf1e13140ad14bfbe837cf52b7a72059a105282
- evidence_after_deploy. After the driver and rollout are authorized, retain the source manifests, the verified replacement manifest and the full CI attempt of its exact merge candidate. Compare the part receipt IDs before and after the rebuild.

## Objective

Build one replacement train on current main from the exact union of the waiting trains’ parts.

## Decision sources

- D-6774 defines combining waiting trains and reusing their part reviews. D-6773 keeps part CI on the writer host, and D-7133 governs the full run at the merge candidate (routing `router/DECISIONS.md:127`, `router/DECISIONS.md:142` and `router/DECISIONS.md:187`). The builder receives the current frozen READY selection in `--parts` and a JSON array of waiting manifests in `--combine`. Use the same fresh main observation, base, grant digest and build snapshot position as the ordinary build (`rust/plangraph-cli/src/land/cli.rs::require_base_is_tip` and `rust/plangraph-cli/src/land/train.rs::BuildOpen`).
- Require at least two distinct source trains. The build identifier and train-tip SHA each identify a distinct source. Reject empty or repeated sources, malformed commit IDs, an input base outside the new main's ancestry, a part absent from its source train tip, a part already contained in main, and a failed Git read. Use full lowercase commit IDs. The output build and branch identify a fresh train. The frozen selection decides the exact PR, head, parent and receipt binding for each output part, using `rust/plangraph-cli/src/land/train.rs::Manifest` and `rust/plangraph-cli/src/land/train.rs::PartIn`. Identical repeated parts coalesce; any difference in head, parent or receipt for one PR refuses. Compare the whole projected union with the complete READY selection by PR and fields, including extra or missing rows, and preserve the frozen selection order before the existing stack sort. Refuse a duplicate PR in the selection. Each declared parent must be present at its declared head or already reachable from main (`rust/plangraph-cli/src/land/train.rs::stack_order` and `rust/plangraph-cli/src/land/train.rs::includable`).
- Build from the selected original part heads. Source train tips and intermediate merge commits supply provenance only. Keep the ordinary main gate, current build's attributes, protected-path rules and build-bound adopted resolutions. No input train's resolution ID transfers to the new build. The choice to publish requires one complete manifest, no left-outs and every selected entry represented with its original receipt. A cap, conflict or skipped dependency that yields a partial result refuses the combined build (`rust/plangraph-cli/src/land/build.rs::build`, `rust/plangraph-cli/src/land/build.rs::verify_manifest_with` and `rust/plangraph-cli/src/land/build.rs::verify_result`).

## State and ownership

- The combined caller owns a fresh name and output branch. Reserve its open artifact with exclusive creation and reject a pre-existing hold, destination branch or final artifacts. Keep source refs and artifacts read-only. Check completeness inside the shared builder before `Checkout::adopt` would hold the result (`rust/plangraph-cli/src/land/build.rs:229`). A returned partial, all-left-out, validation or merge failure leaves no replacement branch, push manifest, or hold ref created by the attempt.
- For a complete candidate, adopt its objects with a create-only hold ref. Add `Checkout::adopt_new` in the current Git helper, importing the object without overwriting the destination and creating `refs/land/hold/NAME` with an absent-ref expectation. Prepare and verify the matching open, result and manifest artifacts before announcing publication. Extend the existing publish path with a create-only mode for the combined caller, preserving the ordinary mode at `rust/plangraph-cli/src/land/build.rs::publish`. On prepublication failure remove the combined attempt's incomplete publication artifacts and release only an owned hold with compare-and-delete against the adopted head. Preserve a conflicting ref or prior build's files. On success release that hold after the branch secures the object. A hard interruption can leave the open record or owned hold for diagnosis; retry with a fresh identity after resolving any published result. Use the existing push manifest at `rust/plangraph-cli/src/land/push.rs::write_manifest`.
- The builder emits one verified branch and head. It leaves PR opening, CI scheduling, source-train retirement and review accounting with the driver. Use `tools/ci_select.py::full_run_required` for the resulting merge candidate. Live proof counts the exact replacement head's full run and the same part receipts. No trial or cancellation action occurs at build time.

## Call paths

- Register `pub mod combine;` in `rust/plangraph-cli/src/land/mod.rs` so the old driver import `land::combine::combine_parts` still resolves. In `combine.rs` declare `#[cfg(test)] #[path = "combine_tests.rs"] mod tests;`. Use the build fixtures from `rust/plangraph-cli/src/land/build_tests.rs::Fx`. Port only the combine-specific tests from the old parallel suite to that test module.
- Extend the actual `rust/plangraph-cli/src/land/cli.rs::run_inner` parser with `--combine FILE` on `build`. Reject duplicate combine flags and their use on other verbs. Route build with the flag to `build_combined_train`; build without it follows `build_train`. Factor only the main observation into a callable seam underneath `run_inner` so the dispatch test uses the production parser, artifact writer and Git build with an injected observation. Production continues to use the existing repository-specific `main_gh` lookup.
- `build_combined_train` projects and validates the input manifests using `combine_parts` against the frozen `Build.parts`, then requests the complete-only outcome from the shared build engine in `build.rs`. Give the driver the same callable when it is implemented. Existing verify, review, admit and push consume ordinary replacement artifacts and use `rust/plangraph-cli/src/land/cli.rs::bind_artifacts` and `rust/plangraph-cli/src/land/push.rs::run`. The normal build continues to verify and publish legitimate partial results and write their left-outs.

## Reuse

- Port and extend the single `combine_parts` implementation in `rust/plangraph-cli/src/land/combine.rs` from a27aef9ad and its two combine-specific fixtures in `rust/plangraph-cli/src/land/parallel_tests.rs`. The replayed base lacks these files. Extend the old PR/head duplicate check to the full parent and receipt binding. Keep the original test name `three_waiting_trains_are_one_bigger_train_built_once_on_the_new_main` when porting its combine portion. The old planner and driver tests remain with their own lane.
- Reuse the builder, replay and receipt helpers in `rust/plangraph-cli/src/land/build.rs` and `rust/plangraph-cli/src/land/train.rs::PartIn::check_receipt`. Keep the chain policy at `rust/plangraph-cli/src/land/chain.rs::validate`. Document the combined command and one-head handoff in `docs/landing-train.md`.

## Tests

The first acceptance command selects every case below through `land::combine::tests`. The second selects the existing `land::build_tests` cases, including its `build_receipt_tests` module.

| Named test | Entry point and required result |
| --- | --- |
| `three_waiting_trains_are_one_bigger_train_built_once_on_the_new_main` | Port the named prior test to `build_combined_train`. Use three distinct old trains, new main, an exact repeated part, a stacked dependency and a READY order different from manifest order. Assert full union, one build result/manifest/branch, exact ordered snapshot and serialized receipts, unchanged input refs and ancestry through the new main and original parts. The one resulting head is the only CI handoff and there are no new part reviews. |
| `invalid_or_incomplete_union_cannot_publish` | Drive `build_combined_train` for one manifest, a repeated source, missing or extra READY parts, conflicting duplicate head/parent/receipt, missing stack parent, landed part, invalid ancestry, cap and genuine Git conflict. Include cap and conflict cases that leave an independently mergeable part and an all-left-out result. Assert refusal identifies the input, no result head/branch or push manifest, no remaining `refs/land/hold/NAME` and no source ref change in every partial case. |
| `combined_build_releases_only_its_hold_after_artifact_failure` | Inject artifact or branch creation failure after full adoption through the shared build/publish path. Prove the candidate hold existed, then verify compare-and-delete cleans the owned ref and leaves a foreign branch/hold and the source refs intact. |
| `build_cli_dispatches_combine_and_rejects_incomplete_requests` | Drive the production parser through the injectable main observation. With a valid flagged request check its replacement branch and artifacts. With otherwise valid ordinary-build arguments, a single source, unequal READY selection or malformed combine file must refuse; ignoring the flag would publish. Also refuse duplicate combine flags and `--combine` on a non-build verb. |
| `ordinary_build_publishes_verified_partial_result` | Drive the existing `build_train` without combine. Set the cap below a two-part READY set. Verify the branch and manifest contain the accepted part; the result preserves the whole selection and reports the other part as left out. This is a preservation fixture and must pass on the base; the four combined cases require the new path. |

## Non-goals

Driver scheduling, source-train retirement, part review scheduling, CI workflow edits and chain-policy changes remain outside this scope.

## Acceptance

`cargo test --offline --locked --manifest-path rust/Cargo.toml -p plangraph-cli --lib land::combine::tests && cargo test --offline --locked --manifest-path rust/Cargo.toml -p plangraph-cli --lib land::build_tests`

Run the five named combine-module cases and the existing build tests. Keep the ordinary and combined build paths covered separately. The card uses the repository context estimator. Attended owns the private acceptance check.
