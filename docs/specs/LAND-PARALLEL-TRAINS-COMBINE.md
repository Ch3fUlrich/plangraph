# LAND-PARALLEL-TRAINS-COMBINE

- plan_source. Keeper item `plangraph:LAND-PARALLEL-TRAINS-COMBINE`, controller show JSON SHA-256 1ba658a9932624b0894f972bf56d681c92dce2a1a528836d87562b56f7389f61.
- base commit. 34510e88476fddb3ad4bd8837b6bd8a774a6257f
- card SHA-256. 988a019354a571d6e6a2b6330953710a58b23fc915f5b7f49a1c6153d0ffaed4
- tree SHA-256. 5237ddb84a5ab746346d98a88f131f4c9c2614fc5c435b3427a4b19e14d50837
- evidence_after_deploy. Record the input manifests, the resulting train manifest and the one full CI attempt for the resulting head through the parallel driver. Compare the part receipt IDs before and after the rebuild.

## Objective

Build one replacement train on current main from the exact union of the waiting trains’ parts.

## Decision sources

- D-6774 authorizes one full CI per resulting train and reuse of part reviews (routing `router/DECISIONS.md:127`). D-6773 keeps part CI on the writer host (routing `router/DECISIONS.md:142`). The input parts and their existing parent and receipt fields come from `rust/plangraph-cli/src/land/train.rs::Manifest` and `rust/plangraph-cli/src/land/train.rs::PartIn`.
- The build caller supplies the current frozen READY selection in `--parts`, the proposed waiting manifests in `--combine` as one JSON array, and a fresh build name and snapshot position. Main admission and base identity continue to use `rust/plangraph-cli/src/land/cli.rs::require_base_is_tip` and `rust/plangraph-cli/src/land/train.rs::require_open_main`.
- Require two or more distinct waiting manifests. Require each source base to be an ancestor of the new base, and every carried part head to be reachable from its source tip and still outside the new base. A Git error refuses the request. Project each included manifest part to its `PartIn` fields and preserve the frozen READY selection order. Deduplicate exact repeated parts by PR, and refuse divergent heads, parents or receipts for the same PR. Require this union to equal the complete supplied selection. A parent must be in the union at the declared head or already reachable from the new base. The dependency and replay semantics come from `rust/plangraph-cli/src/land/train.rs::stack_order`, `rust/plangraph-cli/src/land/train.rs::includable` and `rust/plangraph-cli/src/land/build.rs::verify_manifest_with`.
- Only a complete result may be published. Refuse a cap that would cut the union, a conflict or skipped part, or a selected part missing from the finished manifest. Input build IDs, speculative train tips and conflict resolutions have no authority to alter the replacement selection. The existing builder binds resolutions to a build and a prefix at `rust/plangraph-cli/src/land/build.rs::build`.

## State and ownership

- Each input is read-only. Use a fresh build ID, output and train ref. Serialize the manifest, build result and open snapshot under that identity. Reuse the existing detached checkout and its hold ref, as in `rust/plangraph-cli/src/land/build.rs::build`, plus the single publication path in `rust/plangraph-cli/src/land/cli.rs::build_train`. Validate the whole union before publishing. A returned partial result leaves the output branch absent and releases the hold for this attempt. An interrupted attempt uses the standard build artifacts and hold ref for diagnosis. A retry assigns a fresh ID after checking whether the prior attempt published. Source train ownership and retirement remain with the driver.
- Job evidence belongs to the resulting PR and exact resulting head. A successful combined build emits one branch/head for the normal full-CI PR path. The caller opens or resumes one PR for that head. The branch-triggered workflow is the CI entry point at `.github/workflows/tests.yml:6`. Existing source-head runs do not certify the replacement head.

## Call paths

- The CLI parser at `rust/plangraph-cli/src/land/cli.rs::run_inner` adds `--combine` for `build` only. Dispatch to `build_combined_train` with the same main observation and `Build` used by ordinary builds. Give both public build functions the same implementation for verification and publication, with the combined call requiring full inclusion before the publish step. The ordinary build continues to report legitimate left-outs.
- Declare the combine module under `land::cli` and its test module under `land::cli::combine`, with their files listed in the tree. The new callable returns the same result and refusal shape as `rust/plangraph-cli/src/land/cli.rs::build_train`.
- Push uses the emitted part-head manifest at `rust/plangraph-cli/src/land/push.rs::run`. Verify, review and admit consume the replacement open, result, manifest and exact READY selection through `rust/plangraph-cli/src/land/cli.rs::bind_artifacts`. No API takes a waiting train tip as a merge input.

## Reuse

- Reuse `rust/plangraph-cli/src/land/build.rs::build`, `rust/plangraph-cli/src/land/build.rs::verify_result`, and `rust/plangraph-cli/src/land/train.rs::PartIn::check_receipt`. The regular builder still determines the merge order and computes new own-commit digests. Keep the existing second-parent rule at `rust/plangraph-cli/src/land/chain.rs::validate`.
- Reuse the local Git fixture in `rust/plangraph-cli/src/land/build_tests.rs::Fx`. A fresh branch and one verified output demonstrate the build handoff. The deployed driver supplies the one actual full-CI attempt and records its identity.

## Tests

- `land::cli::combine::tests::three_waiting_trains_publish_one_complete_union_on_new_main` drives `build_combined_train` with three old bases, an advance of main, a stacked dependency and an exact duplicate. Assert the verified result has the union once, carries the original receipts byte for byte after serialization, and emits one new train branch and one handoff head. Verify the old tips and refs retain their values. The base has no manifest-union input or combined entry point.
- `land::cli::combine::tests::invalid_or_incomplete_union_cannot_publish` drives the same callable with an inconsistent duplicate, stale READY receipt, missing dependency, already landed part, invalid ancestry, capped union and a real merge conflict. Each row asserts no replacement ref and no successful handoff; refusal identifies the failing part or input. The base builder permits manifest publication when some parts are left out.

## Non-goals

Driver scheduling, red-train attribution, train CI changes, new part approvals, and modifying the accepted first-parent or second-parent rules belong to their existing owners.

## Acceptance

`cargo test --offline --locked --manifest-path rust/Cargo.toml -p plangraph-cli land::cli::combine`

Both named tests must run and pass. The card uses the repository estimator for the pinned context pack and the spec files. The attended design review owns the private acceptance check.
