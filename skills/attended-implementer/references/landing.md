# Landing and the keeper

Read before a landing, a close, or a keeper verb.

## Contents

- Train
- Rollout and rollback
- Keeper
- Commits and gates

## Train

- Fold work into one integration batch, never single PRs:
  `python3 tools/merge_batch.py build --name <name> --prs <n,...> --force-set` once, then
  `python3 tools/merge_batch.py fold --name <name> --prs <n,...> --worktree <your checkout>` for
  later PRs. The pre-push hook refuses an open PR head that the batch state does not record
  (`open_pr_merged`). Branches without a PR merge with plain `git merge --no-ff`.
- Push the batch as `batch/<name>` without a PR: only `lane/*` pushes need a fast-checks receipt,
  and no PR means no CI run.
- When the owner says merge: `python3 tools/merge_batch.py push --name <name>` opens the batch
  PR to main and labels it `ci-full` (REST); `python3 tools/merge_batch.py land --name <name> --batch-pr <n> --approval <file>`
  labels it `ci-full` when its head has no green full run (CI then runs the full suite once) and
  refuses until it is green; run land again when it is. A green full `workflow_dispatch` run on the
  exact head is accepted in place of the pull request run's jobs, so land does not label or wait for
  `ci-full` when that dispatch proof exists.
- `land` refuses a single PR while another is ready (`train_required`): fold it in instead.
- Never merge main into a part to keep it current; the train head merges main once.
- After the merge: tell routing the main sha in one line; delete your worktrees.

## Rollout and rollback

- Write the rollout as code (a script or command in the repository): per step a precondition, the
  change, a readback that proves it, and a rollback that undoes it. Run it dry first. Another
  model family reviews it before its first use. The rollback is dry-run too.
- A step whose precondition fails stops the run; it is not retried by hand.
- Keeper: read the live schema version and the build's before any restart. A restart on an older
  schema than the code needs is refused; on a schema rise, name `MIGRATION <version>` on the PR/GO and deploy with `plangraph keeper-restart CHECKOUT KEEPER_CONFIG MIGRATION_DSN_FILE`, never a plain restart.
- The feeder (`feeder.off` and its unit) stays off until the owner switches it on.

## Keeper

- Two principals: router role (`close-merged`, `priority`, `go-row`, `release` of others'
  claims) and l1 role (`claim`, `define`, `incident`, `evidence`, `release`, `heartbeat`; a claim
  holds a 2 h lease). `define --file` takes `{"items": [{"project", "id", ...}]}`; a new item
  needs a goal reaching it through `depends_on`; add the gate edge yourself.
- When a brief produces definition JSON, run `pg define --check --file FILE` before
  submission so Keeper reports invalid rows before applying the batch.
  Source: `rust/plangraph-cli/tests/keeper_define_check.rs::define_check_reports_batch_errors_without_creating_items_or_events`.
- Closing after a rollout is one command, run once per train, never a reason to wait:
  `plangraph land-train finish --pr <n> --previous-main <sha> --data-repo <data checkout>
  --deploy host=<h>,unit=<u> --note 'rollout done, schema <n>'` with `PG_LAND_KEEPER_ROUTER` and
  `PG_LAND_KEEPER_L1` set to the two keeper CLI wrappers. The dry run prints the GO row (next
  D-id, GO-KEYS from the train commits) and the `go-row check` answer; add `--apply` to open and
  merge the data PR, write the deploy rows and run one `plangraph merge-close` pass as the system
  keeper principal. See the [landing train guide](../../../docs/landing-train.md#close-a-landed-train).
  Check any `Live:` clause on the live host first. `FLAGGED seats_missing` means the reviewer
  families were not witnessed: close, and record the backfill as a lesson.
- Wait for CI with `plangraph wait ci --pr <n>`: it ends with the run, also while `gh` fails
  (the REST runs of the head decide), and a run of failed reads is a named error, not a timeout.
- Report merged-but-not-live items as deploy debt instead of spending turns on them.
- A claim refused as `stale: premise outdated` needs the item edited to cite the newer decisions;
  skip it unless you work on the item.

## Commits and gates

- Trailer `Writer: claude-<model> <session id> (<note>)`; `Hand-Edit: <reason>` only for at most
  50 changed lines; `Gate-Edit:` and `Test-Removal:` need a D-id. One `changelog.d/` fragment per
  change.
- Before a push: `tools/ci_commit_gate.py check --base origin/main --head HEAD`,
  `tools/check_file_size.py` (its line cap: pay added lines by removing lines),
  `tools/split/scrub_check.py --base origin/main --head HEAD .`, `tools/check_changelog_docs.py`.
- Never push main, never force-push, never bypass a hook.
