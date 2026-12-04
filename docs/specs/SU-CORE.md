# SU-CORE

- plan_source. Keeper `plangraph:SU-CORE` from the supplied snapshot, verbatim digest UTF-8 SHA-256 `0e3e87cbdc8a406a0ecb0278221be14e50b7777228a0e31de6c9671688d18ddb`. SU-DOCS is done at merge `9e527b088fe84327d41ae06db99f656c3338d15a`, source `017423556be1024c0d138a9b3a292df0c9a4a5a4`, ancestor of the bound base. Router-data `125fda33346495bf475fffdbcfb23eaf5be9b849`, `router/docs/decisions-log.md:583` (D-6586 keeps this key open) and `router/DECISIONS.md:19` (file-size policy supersedes the old phase cap). Setup core was delivered for AUTOOS-OUT-S1-CLI-CORE in PR 955, merge `abe4ee12ee0e677da1f60ce30c83d6c2d2279511`.
- base commit. `ed105212a98acee19c69b139adee767021a84e7a`.
- card SHA-256. `acf6dd34f7ae344cdb29abbdf36fdf2203d505e3100923668565bf1f54c37bf2`.
- tree SHA-256. `7568d4f2c8edc4b744752c79c77c6961c071263f3893ddcc8286055fcfed8fde`.
- evidence_after_deploy. Retain one exact-head full tests workflow run and attempt with successful exercised Linux and Windows setup contract tests and no skipped required case on either target. No host installation is needed for this CI acceptance.

## Objective

Exercise the shipped setup core through its real entry point on Linux and Windows CI and retain same-attempt proof for both.

## Decision sources

- The design owns the CLI, env-file precedence, embedded manifest, refusal/idempotency, backup, lock and exit rules (`docs/plans/2026-10-16-orchestration-setup.md:105`, `:139`). The shipped implementation includes the env and text merge engine and portable contract checks. Keep the design's existing env and text scope and use the actual CLI entry point. The deferred component scopes are listed in `docs/setup.md:4` and `:28`.
- The completion gap is native Windows CI. At the bound base `.github/workflows/tests.yml:767` only invokes pg-spawnd and worker-core. The contract documentation test explicitly expects Linux-only coverage (`rust/plangraph-cli/tests/setup_contract.rs::setup_documentation_does_not_claim_windows_test_execution`). Add one setup-contract step to the existing Windows job, selected whenever plangraph-cli is selected or the whole workspace is selected. Use the existing cancellation-aware step semantics so a preceding red step cannot hide the coverage. Use `cargo test --locked -p plangraph-cli --test setup_contract --no-fail-fast` from the existing job working directory. Keep the job name, matrix and gate contract. Add the three-line step and retain the surrounding comments, including the cancellation rationale at line 792. The workflow is exempt from the line-count check (`.filesize-allow:6`). Review r1 SU-ALLOW applied. Obtain the workflow's Gate-Edit authorization on the implementation path (`tools/ci_commit_gate.py::GATE_PATHS`).

## State and ownership

- The setup program owns one target lock across read, merge, backup and atomic write. Reuse its embedded manifest, existing regular-target validation and refusal exit codes. Test-only fixture homes belong to the integration test and are cleaned up by their owner. Check and dry-run use the existing read-only path. Exercise temporary directories with process env configured per child and out-of-home local configuration excluded (`rust/plangraph-cli/src/setup.rs::apply`, `rust/plangraph-cli/src/atomic.rs::lock`, `rust/plangraph-cli/src/main.rs:135`).

## Call paths

- Drive `plangraph setup check`, `setup apply --dry-run`, `setup apply` and `env check` through the built binary. Use the existing library entry for synthetic manifests, unknown fields, held-lock contention and backup rotation. Preserve current Linux nextest coverage. The Windows workflow uses the same portable contract target. Compile-time Unix-only assertions are recorded separately, never counted as executed Windows cases (`rust/plangraph-cli/src/main.rs:200`, `:222`, `rust/plangraph-cli/tests/setup_contract.rs::backups_only_on_change_retains_three_and_lock_refuses_competitor`).

## Reuse

- Keep `setup::run_selected`, `env::load`, the existing atomic helpers and the existing CI selector. Update the Linux-only documentation regression in place to parse the checked-in job and enforce the Windows setup-contract step, then require the documentation to match CI. No setup implementation copy (`tools/ci_select.py:28`, `rust/plangraph-cli/src/setup.rs::run_selected`).

## Tests

- `setup_cli_contract_uses_embedded_manifest_and_refuses_unparsable_env` invokes the real binary in a temporary home and asserts initial drift, dry-run read-only state, first apply, unchanged second apply, changed check drift, and refusal preserving invalid bytes. Keep existing backup, lock, partial-failure, env merge and platform tests.
- `setup_documentation_matches_exercised_linux_and_windows_ci` succeeds only when the actual Windows job contains the portable target step and the documentation agrees. Run this invariant first. It fails on the bound base.
- The attended reviewer builds `SETUP_CI_PROOF` independently from the workflow attempt jobs API and actual Linux and Windows test receipts. Use head, tree, numeric run and attempt, suite and one row per platform keyed by `os` with the same head/tree/run/attempt, conclusion, skipped_required, test_count and executed case names. Include the raw listing and both receipt digests in `SETUP_HASHES`. Recheck after replacing one attempt or removing the named Windows case, and expect refusal.

## Non-goals

- Setup hooks, service startup, environment policy, packages and releases, workflow matrix redesign and setup production deployment stay outside this item.

## Acceptance

1. `cargo test --locked --manifest-path rust/Cargo.toml -p plangraph-cli --test setup_contract` runs the two named tests plus the unchanged portable baseline tests. The card checks the test list first to catch a missing case. The Windows integration step and the coverage invariant fail their contract at base.
2. Run the card's `heldout_check` against the independent inputs described above. It must exit nonzero for a missing artifact, inconsistent identity or unmet evidence requirement.
