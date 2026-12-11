---
name: structured-memory
description: "Remember, recall and supersede durable facts in the shared Omnigraph memory graph through the og-memory CLI, the one verified writer for every host and model. Use at session start and before a decision to fetch what was already decided, when a durable decision, rule, preference or convention appears, when a remembered fact changes, or when recall or remember fails. Not for scratch notes, single-session state or rule sources."
---

# Structured memory

One shared graph holds the memory of every session, host and model: the Omnigraph graph
`plangraph`, typed `MemoryRecord` facts plus one `MemorySavedState` each (receipt,
superseded flag), keyed by `(project, kind, slug)`. The scope is a project slug (the
repository folder name) or `global`. Every write, Claude auto-memory files included, goes
through `og-memory` (`rust/og-memory`): it validates, refuses secrets before upload, writes
only on the graph commit it read (`ifGraphCommit`) and reads back.

Memory is recall ("what did we decide"), never the source of a rule: a rule's source is
the file or keeper item that states it, found through AGENTS.md. Write each kind once:
rule and plan to the keeper, state to your card, knowledge to `og-memory remember`.

## Fetch what you need

Native writers without `OG_MEMORY_BASE_URL` and `OG_MEMORY_TOKEN_FILE` skip recall and report the missing configuration in one line.

At session start, and again before a decision in an area you have not recalled yet:

```
og-memory recall --scope project --project <repo>
og-memory recall --scope global
og-memory recall --scope project --project <repo> --query <word>   # narrow by slug or text
```

- Treat a `Rule` fact as a constraint you confirm against its rule source; treat a
  `Decision` fact as settled context. Do not re-litigate an accepted decision.
- Recall prints `saved` (current facts only), `retained-blocked` (writes that did not
  land) and, from the local scan state, `retained-blocked-files`. A retained-blocked
  fact is not saved; never report it as saved.
- `--history true` adds `superseded`, the earlier versions, for when the change matters.
- Non-Claude runs get the same facts without MCP: with `PLANGRAPH_OG_MEMORY_LEGS=on` the
  launcher prepends `og-memory brief --project <repo>` (bounded to 6000 bytes, with the
  graph commit) or an `OG-MEMORY RECALL UNAVAILABLE` banner.
- The omnigraph MCP stays a read path for Claude sessions: call `schema_get` first.
  Never write memory facts with MCP `mutate` or `load`; they bypass validation and
  read-back.

## Remember

Write a fact when it is durable, true beyond this session:

| Fact | kind |
|---|---|
| A decision with its rationale | `Decision` |
| A hard constraint the team must follow | `Rule` |
| A soft, overridable inclination | `Preference` |
| A repeatable pattern, or a pointer to where something lives | `Convention` |

```
og-memory remember --scope project --project <repo> < fact.json
{"version":1,"project":"<repo>","kind":"Decision","slug":"rust-only-new-code",
 "content":"New code is Rust; why: ...","source":{"type":"session","path":"<file or item>",
 "hash":"<commit or any nonblank id>"},"actor":"<model> <session id>","relations":[]}
```

- Slugs: lowercase ASCII letters, digits and single dashes, stable, under 40 characters.
  The same slug and content again is a no-op. Exit 0 prints the receipt (the graph
  commit); only then is the fact saved.
- Use `global` only for facts true in every repository. A project fact in `global` is a bug.
- Non-Claude runs append one envelope per line to `.og-memory/remember.jsonl` in their
  working directory; after a completed run the launcher submits it with
  `og-memory submit --project <repo> --file <path>` (own project or `global` only).

## Supersede

Remember the new content under the same project and slug. The earlier version is kept as
a superseded record (`<slug>-rev-<8 letters>`), recall shows only the current one, and
`--history true` shows both. A changed kind flags the earlier record superseded in place.
There is no delete path; never work around one.
## Claude auto-memory files

Files under `~/.claude/projects/*/memory/` are imported, never changed or deleted:
`user` to Preference, `feedback` to Rule, `project` to Decision, `reference` to
Convention; slug from the file name, the whole file as content, `MEMORY.md` excluded as
the index. The project is the launch directory recorded in the directory's transcripts
(home directory: `global`); a directory without transcripts stays `UnresolvedProject`
until `--project-map <dir>=<slug>` (import) or `project-map.json` in the scan state names
it. Same slug and hash is a duplicate; a changed file from the same host supersedes;
different content from another host is `ConflictingSource`, retained-blocked until
someone remembers the merged fact.

- Import: `og-memory import --root <projects dir> --actor claude-auto-memory@<host>
  --mode offline|dry-run|write --manifest <path>`; the manifest names every input.
- Scan: `og-memory-sync.timer` runs `og-memory sync` every 15 minutes and does nothing
  until `og-memory sync-enable`; `og-memory sync-disable` turns it off, facts and state
  stay; `og-memory sync-status` shows the last run and the lag.

## What never goes in

- Secrets: tokens, keys, passwords, bearer values, PEM blocks. Redaction refuses them
  before upload, and also refuses a run of 32+ hex digits or a 40+ character run mixing
  letters and digits, so keep slugs short and put hashes in words.
- `routing-*` slugs and projects (only the router's `sync-memory-graph --load` writes
  them) and the `Task` kind (work lives in the keeper).
- Transient reasoning, one-off paths, and anything already in code, a changelog, an ADR
  or a keeper item: link to it instead.
## Failures

Exit 1 is a transport or verification failure, exit 2 a content refusal (import, submit).

| Output | Meaning and next step |
|---|---|
| `Outage`, brief banner | Work without recall and say so; absence of a fact is not evidence. No fallback store, no side channel: remember once the server is back. |
| `HttpUnconfigured` | Set `OG_MEMORY_BASE_URL` and `OG_MEMORY_TOKEN_FILE` in `~/.config/plangraph/og-memory.env`; never read the token. |
| `Unknown`, `Unverified` | The write may have committed. Run the same remember again: read-back reconciles without a second write. Never edit the content to retry. |
| `Conflict` | Three conditional attempts lost to concurrent writes; rerun later. |
| `PartialPublication` | The record landed without its state; reads of that project fail closed. Report the commit id to the operator; do not retry. |
| `Refused(Secret)`, `RefusedSecret` | Rewrite the fact without the secret-shaped text. |
| `Refused(...)`, `InvalidScope` | Fix kind, slug, project or `--scope` as named. |

## Raw graph work

Before a raw `query`, `mutate`, `load` or branch operation, or to repair a graph, read
[the runbook](../../docs/omnigraph/runbook.md), [operations](../../docs/omnigraph/operations.md)
and [schema](../../docs/omnigraph/schema.md); the record mapping and write protocol are in
[docs/og-memory-contract.md](../../docs/og-memory-contract.md).
