# Dispatch and handoff

## Choose the next runnable criterion

At each release of capacity, check the last run and the remaining acceptance criteria of eligible items at the current priority. Prefer an item whose last open criterion can be verified now. If the remaining criterion needs an external observation, record the missing evidence and its next check once. Use the slot for other ready work. A busy compiler can still leave capacity for independent source or review work within the host's limits.

Use the existing batch selector for compatible changes that share tests. Bind results to the source, command, toolchain and relevant environment. Reuse a result only when the normal gate accepts it for those inputs. After a lost launch response, reconcile the original run ID and lease before assigning that work again.

For comparable batches, count distinct items with all criteria met per elapsed hour. Derive queue, build, review and correction times from existing run timestamps. Report overlapping stages separately and keep reviewed partials and live closures in their own counts. Compare memory kills, duplicate launches and failed checks alongside throughput. Once the production scheduler enforces a decision above and its regression test passes, replace the manual step with the code and test reference.

## Deliver a brief when SSH is unavailable

If SSH cannot carry a brief, hand the brief file to the named host session by
message over Remote Control: include its contents (or an already accessible
attachment), destination path, base SHA, branch, gates and return contract.
A path on the orchestrator alone is insufficient. The host session writes the
file locally, acknowledges the branch/session identity and starts it once.
Read the result from the pushed branch on GitHub: fetch that exact branch and
verify the returned SHA and artifacts locally. Do not wait for SSH to recover
to read a result already pushed. The orchestrator owns this handoff; writers
retain their brief's push restrictions. If no authorized session can push,
report that blocker instead of claiming a branch result exists.
