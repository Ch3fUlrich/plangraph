# Durable memory envelope v1

Offline `validate` alone constructs `Validated`, retaining source/actor provenance.
| Kind / target type | Property values | Project hub edge |
| --- | --- | --- |
| Decision | slug ← slug; title ← slug; rationale ← content; status ← accepted; date ← empty string | DecidedIn |
| Rule | slug ← slug; statement ← content; severity ← must | ConstrainsProject |
| Convention | slug ← slug; name ← slug; example ← content | AppliesTo |
| Preference | slug ← slug; statement ← content; scope ← project | none |
| Project hub | slug ← project | — |
`global` is allowed; slugs use lowercase ASCII letters/digits and single internal dashes.
Task/routing-* always fail; `sync-memory-graph --load` alone writes routing records.
Live-schema capabilities gate the sole V1 property table; Preference refuses hub links.
All text uses public worker-core redaction; refusals never retain rejected input.

## GQ mapping (V1)

Authority: `rust/og-memory/src/lib.rs` (`Envelope`, `Source`, `Relation`,
`V1`, `validate`), `rust/og-memory/src/io.rs` (`Transport`, `Saved`,
`Snapshot`), and `rust/og-memory/tests/fixtures/memory.pg`.
This is a partial schema mapping, **not permission to enable writes**.
O1–O4 are ANSWERED by D-4743; schema approval is not schema application.
No live Omnigraph calls are needed or permitted for this contract (D-3895).

### Fields, keys, edges, and provenance

All fact types have `@key(slug)`; Project has `@key(slug)` too.
The transport's logical identity is `(project, kind, slug)`, not just slug.
Every row below describes the original fixture mismatch (ANSWERED O2).
“None” means no fixture property exists, not permission to discard the field.
Provenance is caller-supplied, validated/redaction-checked and retained in
`Validated.envelope`; the original fixture cannot persist it (ANSWERED O1).

| Envelope field | Fixture node.property / value | Node key | Edge, direction (GQ spelling) | Provenance / gap |
| --- | --- | --- | --- | --- |
| `version` | None; validation accepts only `1` | None | None | Protocol discriminator; O1: reconstruction/version storage |
| `project` | `Project.slug = project`; `Preference.scope = project` | Project: project; Preference: slug | Decision → Project `decidedIn`; Rule → Project `constrainsProject`; Convention → Project `appliesTo`; Preference: none | Caller scope; O2/O3 |
| `kind` | Selects `Decision`, `Rule`, `Convention`, or `Preference`; no property | Selected type: slug | Selects the hub edge above | Caller discriminator; recoverable from node type |
| `slug` | `Decision.slug`, `Rule.slug`, `Convention.slug`, `Preference.slug`; also `Decision.title` and `Convention.name` | slug, within selected type | None independently | Caller key; title/name are derived copies |
| `content` | `Decision.rationale`, `Rule.statement`, `Convention.example`, `Preference.statement` | Selected type: slug | None | Caller text; source/actor are not encoded in it |
| `source` | None (container for the following three fields) | None | None | O1: preserve the complete container |
| `source.type` | None | None | None | Caller source category; O1 |
| `source.path` | None | None | None | Caller source locator; O1 |
| `source.hash` | None; nonblank required by validation | None | None | Caller source digest; O1 |
| `actor` | None | None | None | Caller attribution; O1 |
| `relations` | None (ordered vector of the following pair) | None | Zero or more validated fact → Project links | Caller relations versus automatic hub link cannot be recovered; O3 |
| `relations[].edge` | No node property; fixture declaration selected by validator | Fact slug + target Project slug (no fixture edge key) | `DecidedIn` → `decidedIn`, `ConstrainsProject` → `constrainsProject`, `AppliesTo` → `appliesTo`, all fact → Project | Input uses PascalCase declaration names; O3 covers ordering/multiplicity |
| `relations[].target_slug` | Target `Project.slug` | Target Project: target_slug | Same outgoing edge as preceding row | Caller target; not necessarily envelope.project; O3 |

The three allowed hub edge declarations are respectively
`DecidedIn: Decision -> Project`, `ConstrainsProject: Rule -> Project`, and
`AppliesTo: Convention -> Project`. GQ uses their lowerCamelCase names.
Validation rejects other edge endpoints, even though the fixture declares
other relational edges. Preference has no allowed fixture edge to Project.
Do not widen acceptance to `Affects`, `Supersedes`, or other fixture edges.

Derived defaults are `Decision.status = accepted`, `Decision.date = ""`,
and `Rule.severity = must`. There is no provenance in those defaults.
`Decision.embedding` is optional, annotated `@embed("rationale")`, and is
not an Envelope field or a caller parameter. No synthetic source, actor,
receipt, timestamp, superseded flag, or project property may be written.

### Parameterized recall projections (query route)

Bind `$project: String` to the validated caller scope, never interpolate it.
These are exact scalar projection blocks in the live 0.13 grammar (checked
against the server): parameters are always declared, filters are property
matches inside `match` (there is no `where` clause), and each column is
aliased, because an unaliased column comes back keyed `var.prop`. They return
candidates, **not complete Envelopes**: the approved companion records are
needed for `Transport::read`. Hub-linked candidates must not be assumed to
belong exclusively to that hub.

```gq
query memoryRecallDecisions($project: String) {
  match { $p: Project { slug: $project } $n: Decision $n decidedIn $p }
  return { $n.slug as slug, $n.title as title, $n.rationale as rationale,
           $n.status as status, $n.date as date }
}
```

```gq
query memoryRecallRules($project: String) {
  match { $p: Project { slug: $project } $n: Rule $n constrainsProject $p }
  return { $n.slug as slug, $n.statement as statement, $n.severity as severity }
}
```

```gq
query memoryRecallConventions($project: String) {
  match { $p: Project { slug: $project } $n: Convention $n appliesTo $p }
  return { $n.slug as slug, $n.name as name, $n.example as example }
}
```

```gq
query memoryRecallPreferences($project: String) {
  match { $n: Preference { scope: $project } }
  return { $n.slug as slug, $n.statement as statement, $n.scope as scope }
}
```

Recall here is exhaustive scalar traversal, not semantic search. No nearest
or bm25 search is specified. Any future nearest/bm25 block MUST declare
typed search parameters and end with an explicit trailing `limit`; a ranked
subset cannot substitute for the snapshot used by remember's equality check.
Do not silently truncate a snapshot; fail closed on incomplete responses.

### Remember and update (mutate route): applied, live

See [the GQ mapping](og-memory-gq-mapping.md) for parameterized upserts,
receipt follow-up and reconciliation (D-4743, D-4745). The schema is
`memory-v1-approved.pg` beside `memory.pg`; OG-MEM-SCHEMA-APPLY applied it to
the shared `plangraph` graph and writes are live through `og-memory`.
Existing fact types and hub edges are unchanged. (History: D-3895's live-write
freeze held until that apply.)

### HTTP 0.13 and read-modify-write preconditions

`origin/lane/og-mem-io-3:rust/og-memory/src/http.rs` establishes a graph-scoped
base route, `POST <base>/query` and
`POST <base>/mutate/if-graph-commit`, with JSON `{query, params}` and
`omnigraph-http-api: 0.13`. Send `Omnigraph-If-Graph-Commit` only for a
read-modify-write mutation, set to the exact nonempty `Snapshot.graph_commit`
from its preceding read. It is not an Envelope field or a GQ parameter.
Recall/query does not send it. All current `Memory::remember` commits are
read-modify-write, including first insertion, so all require it; the boundary
exposes no unconditional mutate fallback.

A **412 means no effects** on nodes or edges: return `Conflict`, re-read the
snapshot, recompute equality/update, and use the new commit on the next
attempt (at most three attempts in `Memory::save`). Never retry with the old
commit or drop the precondition. A lost/malformed mutation response is
`Unknown`, not a retry instruction: read back and reconcile, never replay
automatically. Successful mutation also requires readback and a matching
receipt. `Unverified` may mean committed; it is not rollback.

### Answered questions (schema applied)

1. **O1 — ANSWERED (D-4743), provenance/version:** What approved fixture schema additions or
   durable metadata mechanism store and retrieve `version`, `source.type`,
   `source.path`, `source.hash`, and `actor` losslessly? The fixture has none.
2. **O2 — ANSWERED (D-4743), identity:** How is `(project, kind, slug)` represented when all fact
   keys are only `slug` and the fixture says one Project per graph? Are
   projects isolated graphs, or is an approved composite-key schema needed?
   How are cross-project target slugs resolved without changing caller slugs?
3. **O3 — ANSWERED (D-4743), relations/scope:** How are the owner project, automatic hub link,
   and explicit `relations` distinguished, with vector order and duplicate
   multiplicity preserved? Extra hub targets otherwise leak recall scope;
   the fixture has no relation provenance or ordering properties.
4. **O4 — ANSWERED (D-4743), saved state:** Where do `Saved.receipt` and `Saved.superseded` come
   from for every fact, including non-Decisions? Does Decision's
   `status = superseded` or the `Supersedes` edge participate, and if so how?
   Neither alone defines the transport's per-fact saved state.
5. **O5 — ANSWERED:** SDK response fields and snapshot pinning are documented
   below; implementing them is separate from this docs-only contract.
6. **O6 — ANSWERED (grammar and limits):** Verified examples below establish
   keyed insert/upsert and edge operations, but disprove atomic delete plus
   insert in one mutation. The required lossless remember/update remains
   subject to the follow-up protocol below; no live write authorization.

### Primary-source evidence for O5/O6 (offline, round 2)

Source roots (read-only cached packages; no server called, D-3895):
`SDK = the npm-cached Omnigraph 0.13 SDK package (path under the npm cache; cite files relative to the package root)`
and sibling `MCP = ../omnigraph-mcp` relative to SDK.
SDK `package.json:1-3` identifies version 0.13.0; `README.md:3-4`
identifies the HTTP 0.13 contract. Citations below are relative to these roots.
The installed packages contain dist/README files, not standalone tests or
grammar sources; MCP bundles the upstream authoring examples as strings.

#### O5 — exact response fields, completeness, consistent reads

* Query wire response: `graph_commit_id?: string | null`, `query_name`,
  `row_count`, `rows`, `target`, optional `columns`; **no receipt field**
  (`SDK/dist/index.d.ts:842-856`). The ID and rows come from one pinned
  version (`:845-849`). Public SDK result is `graphCommitId`, `queryName`,
  `rowCount`, `rows`, `target`, `columns` via `Camelize` (`:1008-1011`,
  `:1028-1029`; `SDK/README.md:41-43`). Reject missing/null commit IDs for
  the memory read-modify-write boundary rather than fabricating one.
* Mutate wire response: `commit: null | CommitOutput`, `affected_nodes`,
  `affected_edges`, `branch`, `query_name`, optional `actor_id`/`outcome`
  (`SDK/dist/index.d.ts:265-289`). The receipt is **the `commit` object**,
  not a field named `receipt`. It contains `graph_commit_id`, `created_at`
  (Unix microseconds), `graph_manifest_version`, optional `actor_id`,
  `graph_branch`, `parent_commit_id`, `merged_parent_commit_id`
  (`:335-346`). SDK spelling is `commit.graphCommitId`, `createdAt`,
  `graphManifestVersion`, etc. (`:1016-1018`). For data mutations,
  `commit: null` means successful no-op (`:1575-1589`); affected counts
  are not a receipt. Mapping this operation receipt to per-fact saved state
   uses the approved O4 companion state, not the recall response envelope.
* QueryRequest/ReadOutput have **no pagination/page-token fields**
  (`SDK/dist/index.d.ts:809-856`); do not invent query continuation.
  Change-diff pages instead use wire `next_page_token` (`:323-331`),
  public `nextPageToken`, and request `pageToken` (`:1304-1309`). Feed
  durable `cursor` is different: follow all tokens with unchanged filters
  and branch, omit `start`/`cursor`, and save only the terminal cursor
  (`SDK/README.md:110-123`). These are not recall-query page tokens.
  Exhaustive recall must consume the full unbounded scalar query response
  or fail closed; large full-graph inspection should use export instead
  (MCP bundled authoring guidance, final inspection section).
* Read the first recall query on the intended branch, retain its nonempty
  `graphCommitId`, then send **`snapshot: thatId` and no `branch`** for
  every subsequent recall query. Request `snapshot` and `branch` are
  exclusive (`SDK/dist/index.d.ts:809-840`); snapshot means graph commit ID,
  not the opaque response header (`:1423-1426`; `SDK/README.md:133-136`).
  Require matching response commit IDs throughout. If a pinned read fails,
  abandon the partial set; never fall back to current head. Use the first
  read's ID as `ifGraphCommit` on the eventual conditional mutation
  (`SDK/README.md:65-71`), not a separate branch-head lookup.

#### O6 — verified mutation examples, not approved memory writes

MCP's bundled `QUERIES_MD` export contains sections
“Parameterization”, “Mutations / Insert”, “Insert edge”, “Update”,
“Delete”, and “Multi-statement” are the primary examples below.
All are named `query` blocks, dispatched through mutate, not GraphQL
`mutation` wrappers. Typed values go in `params`, never interpolation.

```gq
query add_signal($slug: String, $name: String, $brief: String,
                 $stagingTimestamp: DateTime, $createdAt: DateTime, $updatedAt: DateTime) {
    insert Signal {
        slug: $slug, name: $name, brief: $brief,
        stagingTimestamp: $stagingTimestamp,
        createdAt: $createdAt, updatedAt: $updatedAt
    }
}
query link_signal_forms_pattern($signal: String, $pattern: String) {
    insert FormsPattern { from: $signal, to: $pattern }
}
```

The same source explicitly says there is **no `upsert` keyword**:
`insert` on a node/edge with `@key` upserts the derived identity.
Without an edge key, repeated inserts create parallel edges; the memory
fixture's hub edges are unkeyed, so endpoint pairs do not imply deduplication.
Edge removal spelling shown there is
`delete FormsPattern where @src = $signal` (all outgoing matching edges),
inside a named `query` declaring `$signal: String`. This is not a verified
single-pair deletion example; do not silently narrow or expand its scope.
Exact multi-statement example from that same source:

```gq
query add_and_link($slug: String, $pattern: String, $createdAt: DateTime, $updatedAt: DateTime) {
    insert Signal { slug: $slug, name: $slug, brief: $slug,
                    stagingTimestamp: $createdAt, createdAt: $createdAt, updatedAt: $updatedAt }
    insert FormsPattern { from: $slug, to: $pattern }
}
```

This is constructive and atomic (`SDK/dist/index.d.ts:1575-1576`).
The MCP “D₂ rule” explicitly refuses mixing delete with insert/update
before any effects, even if lint passes. Delete/reinsert requires **two
separate mutations**, not an atomic replacement. Edge update is unsupported;
keyed edge reinsert can update non-key properties. Receipt return is the
HTTP envelope described in O5, not a GQ `return` clause. The cached examples
verify String/DateTime typed binding but do not establish a named enum
parameter type; do not invent one for memory status/severity. Inline enum
schema syntax is documented in MCP's bundled schema authoring examples.

### Operator decision packet — O1–O4 ANSWERED (D-4743)

All blocks below were **APPROVED (D-4743)** and are now **applied by
OG-MEM-SCHEMA-APPLY** to the shared `plangraph` graph; writes are live. (History:
this packet recorded the approval before that apply.) The operator approved this
additive companion representation; existing keyed fact types and hub edges
remain unchanged. New types avoid unsupported in-place key changes (MCP bundled
schema authoring examples, “Keep @key stable”). Names are approved schema
identifiers, never caller values.

**O2 APPROVED (D-4743), applied — identity:** introduce a companion authoritative record;
retain caller slug separately from its composite derived identity. `kind`
must be validated to the four allowed kinds; project targets use Project.slug.
Existing fact nodes become projections, not authoritative cross-project keys.

```pg
node MemoryRecord {
  project: String
  kind: String
  slug: String
  content: String
  @key(project, kind, slug)
}
```

**O1 APPROVED (D-4743), applied — provenance/version:** include these nullable additions on
MemoryRecord; enforce complete presence for new V1 records and reject legacy
records missing metadata rather than synthesizing provenance.

```pg
// Properties inside MemoryRecord
version: I32?
sourceType: String?
sourcePath: String?
sourceHash: String?
actor: String?
```

**O3 APPROVED (D-4743), applied — scope/relations:** owner scope is MemoryRecord.project;
automatic hub links are projections only. Store the exact ordered relation
pair vector as canonical JSON in one scalar, preserving duplicates and empty
vectors; decode/validate before recall. No extra target changes owner scope.

```pg
// Property inside MemoryRecord; canonical array of {edge, target_slug}
relationsJson: String?
```

**O4 APPROVED (D-4743), applied — saved state:** a companion keyed state record can store an
explicit superseded flag and a serialized exact commit receipt per record.
It must not be populated with a guessed future receipt: publication returns
the receipt only afterward. Use the approved conditional follow-up
state write/reconciliation protocol; this is not an atomic saved-state claim.
Decision.status and Supersedes remain unrelated unless separately approved.

```pg
node MemorySavedState {
  project: String
  kind: String
  slug: String
  receiptJson: String
  superseded: Bool
  @key(project, kind, slug)
}
```

## Local CLI configuration and recall

The interactive CLI reads `og-memory.env` under `${XDG_CONFIG_HOME:-$HOME/.config}/plangraph`.
Use `OG_MEMORY_BASE_URL` for the full graph route and `OG_MEMORY_TOKEN_FILE` for
the path of the protected credential file. Process settings override file settings.
The CLI reads the file as UTF-8 assignments and accepts a leading byte-order mark.

By default, `og-memory recall` limits each output section and reports how many
records were omitted. Narrow the recall with `--query`, or pass `--full true` to
print all records returned by the transport. `--history true` includes superseded
versions.

The CLI uses its offline copy only for central graph recalls. A writer or
alternate graph outage is reported to the caller. A contract mismatch
reported during `snapshot-pull` also queues a routing alert.

Memory validation refuses recognizable credentials and high-entropy unlabeled
tokens. Credential assignments with literal values are refused even when the field name
ends in a configuration-like suffix. Operational paths, keeper keys, slugs and configuration
prose can be stored. The scanner rechecks old secret refusals under the current policy
with a fresh retry budget. It continues to advance checkpoints only after verification.
An imported memory file may start with a UTF-8 byte-order mark before its
frontmatter. The scanner preserves the original content and hashes its bytes.

## Writer graph

The launcher uses `brief` and `submit` against the `plangraph-writers` graph.
Provision the MemoryRecord and MemorySavedState schema and a token whose server
permissions are limited to that graph. Set `OG_MEMORY_WRITER_BASE_URL`,
`OG_MEMORY_WRITER_TOKEN_FILE` and `OG_MEMORY_WRITER_PRIVATE_TERMS_FILE` in
`og-memory-writer.env` in the per-user Plangraph config directory. The terms
file lists private project slugs, paths, and host names, one case-insensitive
literal per line. A leading UTF-8 byte-order mark is allowed. On Unix, bearer
tokens and writer terms share a regular-file check that refuses any group or
other permission bits and owner execute permission. Use mode `0600` or `0400`
under the launcher or operator account. Keep the private graph credential,
outage copy, and unsynced inputs in the attended account. Writer graph operations
accept the `plangraph` and `global` projects and reject configured private terms
in every envelope field.

The Unix token and writer terms tests use the shared
`executable_test_support::write_private_executable` writer to publish `0700`
rejection fixtures atomically. They also check owner-only and shared data modes.

For promotion, the operator recalls the public fact using writer graph access
for the read, reviews the whole envelope and records the source graph commit,
then submits the reviewed envelope with private graph access through
`og-memory remember --scope project --project plangraph`. The same verified
writer provides read-back in both graphs. Use global scope for a global fact.

The startup brief checks Omnigraph health before recall. An explicit
compatibility error goes to the [routing alert outbox](omnigraph/operations.md).

## Read-only outage copy

On Linux, `plangraph bootstrap-memory-copy` installs `og-memory-copy.timer`
to run `og-memory snapshot-pull` every fifteen minutes.
Pulls have three minutes and interactive requests have ten seconds.
Configure `OG_MEMORY_BASE_URL` and `OG_MEMORY_TOKEN_FILE` with the graph's export grant.
The pull sends `POST changes/baseline` to the `plangraph` graph using Omnigraph HTTP 0.13.
The response streams records at a single commit. The client requires a complete
response ending with the commit ID before atomically replacing the 0600 copy
under `$XDG_STATE_HOME/og-memory` (default `~/.local/state/og-memory`). A failed pull
keeps the previous copy. The pull caps the copy at 64 MiB and uses the host disk alarm
floor by default. `OG_MEMORY_SNAPSHOT_MIN_FREE_BYTES` sets a positive reserve in bytes.
Run `og-memory snapshot-pull --dry-run` to plan without network or file writes.

`og-memory recall` tries central access first. During an outage, the CLI can
give results from the copy, with a `stale` line stating its commit and age in
seconds. An authorization refusal stays an error. The MCP keeps using the
central graph. `og-memory doctor` reports the local copy's commit and age.
During an outage, CLI `remember` fails and retains the validated input in the
private `unsynced` directory for the operator to submit after recovery.
