# LE-CLASS-SEARCH-SINGULAR-HIT-REFUSED

- plan_source. Keeper item `plangraph:LE-CLASS-SEARCH-SINGULAR-HIT-REFUSED`, verbatim input digest SHA-256 `d1d7873c5169827f749f9d688dd06296a273a3791cf4c73058787baae6ae8994`. D-7158, the handover repository's `router/docs/decisions-log.md:14` at `125fda33346495bf475fffdbcfb23eaf5be9b849`. Partial range fix `4aa90c7cf8777961e31bc8c5417cd75eeb5d7b7e` is in the bound base and expressly excludes hook behavior. No keeper dependency is listed. The reviewed `plangraph:COMMIT-MSG-HOOK-GIT-PARITY` works from `6e0289ba17daa2ada6e862f35601ab6964e62cab`; its lane is reference only for this item. If both land, serialize their shared hook and parser edits and rerun both suites.
- base commit. `787fb9945c0306bc2d16f9a4adcd18b0de541172`.
- card SHA-256. `f118e399372f16abc78d64ffcd189dae6be324fed6833b453e27bd3ce5fd1f22`.
- tree SHA-256. `dffcee6d2bed01b02acb97a7b9b82bbc21e8a8808dac79449ae3452ffb9e67e9`.
- evidence_after_deploy. After normal hook release, use `commit-msg --install CHECKOUT`, make an ordinary commit on a disposable branch for each valid form and attempt one malformed commit. Capture the installed binary digest, checked release head, actual Git exit status, accepted commit bodies and `pg-policy --class-search --range BASE` result for the same commits. Confirm the malformed commit leaves the branch tip unchanged. Exercise every selected hook release host with zero skips.

## Objective

Make the writer commit hook reject malformed Class-Search lines using the same parser as the range gate, with both singular and plural forms accepted.

## Decision sources

- Use the anchored grammar and count relationship of `rust/pg-policy/src/main.rs::class_search` (`:253` through `:262`). Accept optional eight-hex source prefix, a nonempty pattern, integer counts with changed no greater than hits, singular or plural, and no trailing prose. Preserve the existing saved-commit lookup and repair semantics in `rust/pg-policy/src/main.rs::later_class_search`.
- Validate every exact `Class-Search:` line in the cleaned message body consumed by `rust/pg-hook/src/commit_msg.rs::run`. Use the same subject/body split as the range checker’s Git `%b` input. A commit without any such line retains existing behavior. Hook refusal includes the expected form already printed by the range checker, including the singular spelling and end-of-line rule.

## State and ownership

The grammar and diagnostic live in a small Rust library inside `pg-policy` with no Git I/O. The hook checks the cleaned bytes it already produced, using the existing UTF-8 error convention. Refusal happens before Git updates the ref and leaves the message for correction. The existing installed attribution validator remains the owner of Writer and other trailer rules (`rust/pg-hook/src/commit_msg.rs::run`).

## Call paths

Route both current-body and follow-up line checks in `class_search` and `later_class_search` through the shared parser. Add the same parser call to the installed `commit-msg` entry after cleanup and before it returns success. Keep the fast-check caller on the existing range command (`tools/check_new_code_lang.py:40`, `rust/pg-policy/src/main.rs::main`).

## Reuse

Extract the existing regex and count checks instead of introducing a third grammar. Expose the parsed optional prefix separately so the range gate can keep its existing SHA checks. Reuse `git` and `repo` from `rust/pg-hook/tests/commit_message.rs:5` and `:18`. Make those fixture helpers crate-visible and import the file as a module in the new integration target. Keep the existing target and run its original suite separately with the card command. Keep the independent range cases from `rust/pg-policy/tests/plan_item_trailers.rs`.

## Tests

- `rust/pg-hook/tests/class_search_commit_message.rs::real_commits_and_range_agree_on_class_search_grammar` drives real `git commit` with the installed binary. Assert valid singular and plural messages are committed, and invalid trailing prose, impossible counts, and malformed syntax are refused while leaving the ref unchanged. A message with a valid record followed by a malformed record also refuses at commit time. Assert the subprocess exit statuses (integers, zero for accepted forms and nonzero for malformed forms), the refs from `git rev-parse HEAD` (full SHA strings), and diagnostic text containing `Class-Search: <pattern> -> <n> hits, <m> changed`, `hit` for one and the end-of-line requirement (`rust/pg-policy/src/main.rs:304`).
- The same fixture feeds the accepted Git objects to the candidate policy CLI with the existing fix-commit convention. The card builds the `pg-policy` binary, takes its absolute executable from Cargo's `compiler-artifact` JSON, and exports it as `PG_POLICY_BIN` for the `pg-hook` test. Use the same artifact lookup convention as `tools/preflight.py::compile_policy`. The fixture requires that explicit executable and invokes it as `pg-policy --class-search --range BASE` with the temporary Git repository as its working directory. Require a real policy exit status for both valid forms. The hook half also asserts refusal for malformed input and the unchanged ref. A missing or invalid executable is a test failure. Use the unchanged range test suite for follow-up repairs and trailing text (`rust/pg-policy/tests/plan_item_trailers.rs::class_search_accepts_hit_and_hits_and_refuses_trailing_prose_with_the_form`). The pinned base runs eight legacy `commit_message` tests and has no `class_search_commit_message` Cargo target. The new target’s named fixture covers the commit-time negative cases absent from that suite. The pinned range check already accepts the singular form.

## Non-goals

Git cleanup parity, merge-hook policy, changes to the meaning of fix commits, and rewriting previously pushed messages. Preserve `tools/ci_commit_gate.py::message_violations` and the existing fast-check entry.

## Acceptance

Run the card command and require the named real-commit test to execute. Run the held-out range and fast-check suites from the bound base against the candidate. The attended canary repeats the Git commands with valid and malformed input on each selected host and checks the saved body, commit exit, ref movement and exact range verdict. Any skipped host, missing verdict or wrong diagnostic fails.

The independent check `installed_hook_and_range_match_on_each_host` runs `git commit`,
`git log -1 --format=%B`, `git rev-parse HEAD` and `pg-policy --class-search --range BASE`
under the installed release. It fails if the roster and exercised hosts differ, an expected
form is refused, a malformed message advances the ref, or cleanup changes which lines the
hook and range gate see.
