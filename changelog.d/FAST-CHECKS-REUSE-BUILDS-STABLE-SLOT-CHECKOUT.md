Fast checks keep one persistent checkout per cargo slot (`slot-N.src`), moved to each head in place, so unchanged files keep their mtime and only the changed crates and their dependents rebuild; the slot is leased before the checkout. The pool size is `min(free disk / slot, cores / 4, RAM / 6 GiB)`, at least two by cores and RAM (or `PLANGRAPH_POOL_SLOTS`) instead of a fixed three, and dependencies build with line tables only.
Native Codex writers queue for an exclusive Cargo pool slot and keep it for
writer turns, owned fast checks and the push gate. Plain navigation queries use
the index built for the admitted base. Configured memory endpoint and token-file
variables reach the writer without passing a token in the environment.
- Keep the native memory fallback in the structured-memory skill's existing
  failure entry to meet the 120-line budget.
- Native writers on older pg-ctx installations use a pinned index and record
  a warning when the tool does not support publishing a worktree default.
