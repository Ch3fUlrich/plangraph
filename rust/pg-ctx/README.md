# pg-ctx navigation

Build and install the CLI from the Rust workspace with
`cargo install --locked --path pg-ctx`. Run `pg-ctx nav-build` from any
directory in the worktree. The command reads committed Git blobs of HEAD, or
of the commit named by `--commit REV`, and prints a JSON report with the
`index_identity` and `index_commit` it published.

Both caches live under `pg-ctx/` in the repository's common Git directory,
so every linked worktree shares them:

- `syntax/` holds one parse result per Git blob ID, grammar and extractor
  version, with no path inside. A rename within one grammar reuses it; the
  same bytes under another grammar (`.js` to `.ts`) are parsed again.
- `index/` holds one assembled index per identity: the SHA-256 of the
  commit, the index schema and extractor versions, and the bytes of the
  rules snapshot, the links file and each SCIP input with its prefix. An
  absent input differs from an empty one. Changing only the rules builds a
  new index without parsing any file again.

Each cache has its own byte cap, `PG_CTX_SYNTAX_CACHE_BYTES` (default
256 MiB) and `PG_CTX_INDEX_CACHE_BYTES` (default 1 GiB), set in the
disk-hygiene configuration. A read refreshes an entry's recency; each
publication evicts least recently used entries until the cache fits its
cap. An assembled index larger than its cap is refused and the existing
entries stay. Publication and eviction hold the cache root's exclusive
lock and queries hold its shared lock. An evicted entry is rebuilt from
the same inputs with the same identity. The report's `syntax_parsed`,
`syntax_reused` and `reused` fields show what the build reused.

Generate SCIP inputs with `rust-analyzer scip` and `scip-python index` from
the same clean commit. Pass each output as `--scip FILE`. Use
`--scip-at rust FILE`, for example, if the producer's project root was the
repository's `rust/` directory. The producer must match the commit being
indexed. SCIP files can omit embedded source and don't carry a Git commit.
The build validates paths, source ranges, and embedded text if provided.

Pass `--rules FILE` for an external snapshot of `router/DECISIONS.md` and
`--links FILE` for keeper item references. The links file is a JSON array
with one object per item, for example:

```json
[{"key":"example:NAVIGATION","title":"Navigation","refs":["src/lib.rs::navigate","D-10"]}]
```

`pg-ctx nav 'src/lib.rs::navigate'` returns JSON for a symbol, qualified
symbol, file path, rule identifier, or keeper key. Definition locations
and document sections use one-based inclusive line ranges. SCIP columns
are zero-based UTF-8 byte offsets. Call sites combine SCIP target identity
with tree-sitter call syntax. The report includes SCIP coverage for
relevant paths so an empty caller list can be interpreted in context.
The same query is available as `pg_ctx::nav::navigate`.

Without pinning, the query uses the index of the worktree's last unpinned
build. When HEAD changes or tracked files are edited, it reports
`stale: true` and lists changed paths alongside the indexed result.
Rebuild after committing changes to get locations for the new snapshot.
Untracked files are outside the index.

`pg-ctx nav --commit REV --index IDENTITY KEY` pins the query to one index.
It fails when that index is absent, was built for another commit, or does
not resolve the key, so a consumer never reads a reference from the wrong
snapshot.
