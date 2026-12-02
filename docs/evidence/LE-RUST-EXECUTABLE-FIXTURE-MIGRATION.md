# LE-RUST-EXECUTABLE-FIXTURE-MIGRATION

Item: `plangraph:LE-RUST-EXECUTABLE-FIXTURE-MIGRATION`. Job: `Rust workspace on Linux: fmt, clippy, tests`
(runs `cargo test` over the migrated fixtures). Source: `gh api` of the hosted `tests` workflow, runs created from
2026-11-24T04:00Z, refs `main` pushes and `land/train-*` pull requests only (no lane runs).

## Eligibility

The head contains all six migration commits (`b468042c8`, `9778eca91`, `dc078d4e1`, `8fe6fe87a`, `e30c03818`,
`29a8edb06`) and the Rust job finished `success` or `failure` with `cargo test` output. The log was searched for
`ExecutableFileBusy`, `Text file busy`, `ETXTBSY`, `os error 26`. Reruns count once (`attempt` is the recorded one).

The read-only December 2 audit verified each exact head contains those six
commits. All 22 retained Linux Rust job logs contain test result lines. The
audit recorded matching error-token counts and kept failed jobs in the sample.

## Runs (22 eligible)

| run id | attempt | ref | Rust job id | runner id | job result | busy-exec matches |
|---|---|---|---|---|---|---|
| 45338475207 | 1 | train 32 | 138256164151 | 1000061970 | failure | 0 |
| 45340810098 | 1 | train 33 | 138263828271 | 1000061993 | success | 0 |
| 45344565373 | 2 | main | 138292719909 | 1000062339 | success | 0 |
| 45365578178 | 1 | train 34 | 138346387977 | 1000062720 | success | 0 |
| 45365882966 | 1 | train 35 | 138347516168 | 1000062736 | success | 0 |
| 45370719249 | 1 | train 101 | 138364129785 | 1000062753 | success | 0 |
| 45376229123 | 1 | main | 138383291033 | 1000062788 | success | 0 |
| 45376508081 | 1 | train 37 | 138384207029 | 1000062801 | success | 0 |
| 45376763871 | 1 | train 38 | 138385140998 | 1000062817 | success | 0 |
| 45382096214 | 1 | main | 138403557894 | 1000062839 | success | 0 |
| 45382435951 | 1 | train 39 | 138404812052 | 1000062855 | success | 0 |
| 45385108859 | 1 | train 40 | 138414025163 | 1000062873 | success | 0 |
| 45386891895 | 1 | main | 138420125462 | 1000062888 | success | 0 |
| 45389876685 | 1 | train 41 | 138430574371 | 1000062899 | failure | 0 |
| 45392098779 | 1 | train 102 | 138438342445 | 1000062921 | success | 0 |
| 45392469247 | 1 | train 42 | 138439622435 | 1000062932 | success | 0 |
| 45392622072 | 1 | train 43 | 138440132794 | 1000062955 | success | 0 |
| 45395250720 | 1 | train 44 | 138449334253 | 1000062974 | success | 0 |
| 45395621361 | 1 | main | 138450572911 | 1000062992 | success | 0 |
| 45395984814 | 1 | train 45 | 138451912038 | 1000063007 | success | 0 |
| 45397812809 | 1 | train 46 | 138458305890 | 1000063022 | success | 0 |
| 45415062523 | 1 | train 47 | 138519019453 | 1000063052 | success | 0 |

The 22 Linux Rust job logs contain 5,037 test result lines and zero matches
for the busy-exec tokens.
Twenty jobs succeeded and two failed. Both failed jobs remain in the cohort.
This sample measures the original landed fixture migrations. It predates the
guard extension described below.

## Publication audit

The source sweep checked direct `fs::copy` calls, computed executable-mode
setters, and existing literal setter exemptions across Rust. The installed
fixture `commit-msg` binary, the executable pre-push hook fixture, and the CLI
sibling executable copy now use the shared atomic writer. The interpreted
Python gate remains a data copy with its original permissions.

The [fixture guard](../../rust/worker-core/tests/executable_fixtures.rs) rejects
unapproved computed setters and direct copies. Its
[copy checks](../../rust/worker-core/tests/executable_fixtures/copies.rs)
document exemptions for the production installers and specific data fixtures.
The scan also checked direct hard links. Existing cases publish production
state, manipulate a test lock, or link synthetic JSON data.

The host-sync release test's fake Cargo copies build inputs into a private
target. The real installer waits for the fake Cargo and publishes the release
atomically. The fixture never executes the copied build inputs. The other
embedded test-shell copy swaps synthetic JSON responses.
