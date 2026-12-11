# Plangraph Spawner & Model Routing Architecture — [disk admission and build mounts](operations/spawner-disk-admission.md) · [work drives](operations/worker-disks.md) · [writer feeder](writer-feeder.md) · [model-less check role](operations/spawner-check-role.md)

| Config key | Values | Default / details |
| --- | --- | --- |
| `work_mode` | `auto`, `piecewise`, `batch` | `batch`; [configuration](work-mode.md), [auto rule and route mode/reason output](routing.md#automatic-work-mode-d-5952--rule-341) |

### QUOTA-PAUSE-GATE

The usage owner creates `quota-pause` in the spawner state directory at usage >=95% and unlinks it at reset. Presence alone (including a dangling symlink) pauses admission: no second meter, expiry or automatic clearing. Flag read errors also pause
admission. An empty/unset state falls back to `PLANGRAPH_SPAWN_STATE`, then `$XDG_STATE_HOME/plangraph`; an empty/unset XDG root uses `~/.local/state/plangraph`. Session `launch` and `relaunch` refuse with `quota pause` before invoking the action or
stopping an existing session, without a model filter. Dry runs do not bypass the quota check or write audit records.

For an operator pause, place a regular UTF-8 file named `fleet-launch.pause` in the spawner state directory. Session launch, launch preview and relaunch refuse with the trimmed file contents as the reason; an empty file reports `operator pause`.
Remove the file to resume accepting session launches. Leg-aware checks in launch-spec, pre-launch probing and seat prompt assembly pause legs whose `id` or `model` starts with `claude-`, accepting object or mapping metadata. Known other providers are
unaffected; missing provider metadata is unknown-provider and cannot bypass a pause. `basic-analysis` is the sole exempt role. After stripping one trailing `-<digits>` counter, a role or session name must equal `basic-analysis` or end in
`-basic-analysis`. Thus `<host>-L1-` + `basic-analysis-0412` is exempt; `basic-analysis-helper-0001`, `not-basic-analysisx-0001` and empty names are not. Seat mixins accept `state` or `_state`. Probes check runner roots (`state`, `_state`,
`state_root`) or environment defaults before resolving the probe store, then check its `state_root` or database parent if no runner root was configured. Launch-spec retains its required `state` and `role` request fields; quota refusals use reason
code `quota_pause`. Omitted required fields remain invalid requests, not environment-defaulted builds. The deployed ctx-watchdog skips its external router call with one alert line for either a flag or symlink, or a missing, invalid, unreadable or
unsearchable state directory. Its home fallback is systemd `%h`, independent of the manager's `HOME`; redeploy the service template to apply the guard.

Source mode leaves only computed credential-name assignments readable (calls, subscripts, bracketed values without a string literal; literals are masked), for spawner-generated review git diffs and tracked context-file content; private-key blocks are masked in both modes, a slice or hunk inside a key block (judged on the whole file) is withheld, and token-shaped rules remain. Internal exact spans, never framing markers, keep caller text/card fields under the full scrubber at the final prompt boundary; command/stdin and prompt records use that same result. Source mode never applies to env, logs, stdout/stderr tails, run records or caller text, and has no flag, env, card, CLI or MCP switch.
Python and Rust order: complete/truncated PEM, Bearer, then plain-mode pre-pass P (Python first masks wider names as below):
shield every matched assignment's name/quote/separator with an indexed marker
`U+E000 + decimal index + U+E001`, leaving values untouched; run the wrapped join,
then restore the names.
P escapes literal opening markers before shielding so they stay readable and cannot disable the wrapped join.
Then main's order runs: full assignments, wrapped prefixed tokens, URL userinfo,
token catalog and JWT. P protects only OLD matched names; the unchanged joins can still eat wider names.
Source mode (`redact_source`) joins wrapped tokens first, skips P, and masks literal assignment values; computed ones stay.
Python masks wider plain assignments and exact `os.environ` subscript assignments through the physical line end (CR/LF only), before P. D-5703 extends those masks through any intersecting wrapped span that pre-A1 main already masked, including its final physical line; OLD behavior and both joins are unchanged. A1 masks the value before a join can eat the wider name (a1-J03); slice C still owns name preservation.
Exact new double-quoted colon keys remain open gap A2, the JSON-key rule. Next-line and backslash continuation forms remain open gap slice C REDACT-ASSIGN-JOIN-GAPS; neither join is fixed.
JSON-tail limit-loss: a wider plain assignment hides the rest of its line, including later limit evidence inside JSON strings or dict-style text. Structured 429/402 JSON readers can lose limit evidence after scrubbing; dict-style lines are not read even raw, while raw streaming refusal detection and raw step accounting still run before scrubbing.
Slice A2 also owns three known gaps: a wider name starting where an older-rule match ends is not masked yet; a wider name hides the whole rest of its line, including a later older-rule label; and quoted keys with blanks before the colon stay as on main.
Under D-5703, fixture-known readable credential portions are compared against local git-loaded pre-A1 e7964367 modules and tagged with their owner, not endorsed as correct. A2 owns below-floor wrapped assignment continuation a1-J04 (5); slice C owns remaining join gaps; Rust-readable expectations belong to slice B `plangraph:REDACT-RUST-NAME-SCOPE-ALIGN`. The old Python assignment rule already consumes the stray closing bracket in `API_KEY=[REDACTED]]`.
D-5751 pins both historical modules to full commit `e7964367542646ea603a1fc84f67f7036b298bcb` and checks helper identity plus an A1-only behavior difference, preventing absolute imports from silently using the current scanner. The LF/CRLF-before-separator fixture rows retain slice C ownership. The Python and Rust parity tests require wrapped assignments to be masked even when the input carries literal U+E000, U+E001 or indexed markers. Mask-growth tests preserve literal placeholders and reject ambiguous alignments. Both Python modules' work is counted, with a separate child CPU limit covering C-regex blank-run work.
Secrecy-safe over-masks remain unchanged: mismatched or half quotes around wider names, Unicode line and paragraph separators counted as blanks, and a comparison sign after a subscript name.
The catalog covers OpenAI, GitHub, Slack, AWS and Google prefixes; wrapped bodies
share its alphabets/floors and bounded 4096-byte LF/CRLF joins.
Source spans must start and end on line boundaries; invalid spans (even empty ones) withhold the prompt.
Long hex (32+), then base64/url-safe blobs (40+, mixing letters and digits), run
only on child output via Python's `redact_output`, and as part of Rust's `redact`.
Python never runs these broad rules on prompts or record structures: SHAs and hashes
must stay readable there, including run IDs, card hashes and prompt SHA-256 fields. Run records add immutable process-load `tree_sha` and `tree_branch` (or `detached`) captured once by a bounded Git read when the spawner code loads, independent of the job cwd and later checkout moves; record persistence performs no Git I/O; old records may omit them. A code path without its own `.git` marker records null identity, a `tree_absent` reason and a warning, including installed packages within an enclosing project checkout. See [checkout auditing](fleet-sync.md#production-checkout-guard-and-audit).
Stored stdout/stderr tails and `live.log` have already passed the output scrubber at collection. The supervisor stderr log rotates by copy and in-place truncate, so its path is never absent.
Exact word-boundary 40-hex commit SHAs (either case) resolved from `card.diff_ref` (`head` and `base`) or resolved as commits in the run cwd from the run's own prompt via `git cat-file --batch-check` stay visible in run output (`stdout_tail`, `live.log`, `prompt.txt`, child stdin and `seat/review.txt`); any other 40-hex or longer hex/blob token (including a 64-hex token containing an allowlisted SHA, or one joined to it by `-`, `+` or a hex fragment) remains masked. Only a path-shaped token (`/` or the token edge on both sides, no hex fragment of 8+ digits beside it) keeps an allowlisted SHA.

### Prompt delivery

Prompts travel by stdin or file on every launch path (D-5233). The [spawner prompt rules](operations/spawner-prompt-rules.md)
cover transport contracts, validation, failures, fixer reports, and retries. For briefs built by plangraph or the native writer, tool-less reviews place the context pack and diff before the closing output contract.
An explicit read request in a tool-less review or judge needs the requested material in the prompt or receives `toolless_needs_inline`. Context paths can remain as references.

### MiMo seat timeouts and reasoning-only output

The Python watchdog ends an inline attempt after ten minutes or three failed tool calls, allowing the next leg to run within the shared deadline. Its tick also runs `pg-spawnd round-watch` for writer sessions: one telemetry row per round with the minutes by cause (`--digest` prints the median and shares per host; each native writer turn books its stage intervals as its own round; `--telemetry-only` books rows and acts on nothing). A background command is ended only when the writer's blocking task-output calls on it have spent over 15 minutes inside those calls (the union of the spans of the calls of one episode: overlapping calls count once, idle time between calls not at all, a late result of an earlier episode adds nothing; back-to-back calls within 30 s of each other are one wait, as one call blocks only minutes) and a call of that same episode is open (a call an interruption left behind authorises nothing for a later episode). Before any signal the watchdog appends a line saying why to the owner's own output through the owner's descriptor, after checking its start time and the inode it was recorded with; the line tells the writer and proves nothing. The owner is the process that was found, identified by its start time (where it writes to now does not matter); the signal is SIGTERM to each member of the launching process group, sent through a pidfd after the member's start time and group are checked again; SIGKILL escalates the same way. A stop counts only after the kernel accepted a signal for a member seen alive and that acceptance is written to the action file, and only once nothing of the group is left; a crash before that record leaves a released or finished stop and no strike, whatever exit code the harness reports. A shell loop that reads the task's output path books wait minutes for telemetry but never authorises a stop. The writer is told once; a second stop in one round closes the round BLOCKED: its minutes are booked up to the close, later lines are not, and the live session is stopped and confirmed gone through a strict `claude agents` listing once its BLOCKED notices are delivered, or 10 minutes after the block if the bridge is down or the notices cannot be queued. `fleet-launch --respawn` and `Sessions.relaunch` refuse that session. Command text is redacted in notices, the BLOCKED record, the refusals and the watchdog log.
See [MiMo seats](operations/spawner-mimo-seats.md) for reasoning-only output retries (MIMO-VERDICT-TIMEOUTS, MIMO-REASONING-OUTPUT-LIMIT).
A review card with an empty diff fails once with `empty_diff` before any leg.

### Writer result finalization
Terminal saves dispatch review verdicts to the keeper:
- `verdict.json` audits outcomes; `verdict.delivered` stops replay.
- Invalid evidence, missing keys, unwitnessed families and unparseable verdicts skip.
- Pre-verifier I/O/import failures retry at most three times; lock failures defer without journal writes.
- Verifier exit codes govern retries. Configured keeper admission runs before launch and a failed admission refuses the launch. Dry runs leave admission untouched. A sending journal with a bound payload retries that exact decision against the keeper receipt. Historical sending records without a proven payload go to routing recovery.
- Remove both journal and marker explicitly to requeue after repair.
- Delivery markers stop retries even when the completion field is absent.
Spawn records take `item_key` (or the legacy `item` alias) from the card, falling back to `PLANGRAPH_SPAWN_ITEM` only when neither card field supplies a value. Python and `pg-spawnd` require an ASCII `project:ID` key (at most 200 characters total and 180 in the ID); invalid explicit values stay null with a warning rather than falling through to another identity. Prompt mentions never supply an item key. Review/judge records without a key retain a `seat_item_missing` warning event. Main's verdict outbox above is the only automatic posting path; record-derived posting refuses a `--key` that differs from a recorded `item_key`, including null. At launch, item seats record the keeper's epoch, review round, head, and seat run in `request.verdict_binding`. Legacy records without a proven binding remain discoverable for routing recovery. A batch card's `item_keys` (valid keys, at most 50) are stored on the record and shown in local and remote `ps` rows. A landed part's seat is started with `plangraph review --head PART_HEAD --item KEY --item KEY`: the launcher refuses a malformed or oversized list before any route or spawn, deduplicates it in input order, and gives every route and split-seat card the first key as `item`, the whole list as `item_keys` and the resolved head as `diff_ref.head`; the merge close reader then counts that one run for every listed key at that exact head.

A native writer places its fast checks on the least-loaded eligible fleet host (see [native writer run contract](native-codex-writer.md#fast-check-placement)); `plangraph-spawn resume RUN_ID --prompt-file PATH` resumes a fix round on the owning host ([resume](native-codex-writer.md#resume-a-fix-round)).
The placement probe receives the writer's Cargo target reservation. The check runner configures Cargo on the host that executes the check.

Python spawn identity removes repeated copies of the same project prefix before launching (for example, `demo:demo:KEY` becomes `demo:KEY`); other colon-qualified IDs remain intact. Record-derived completion SHAs must be exactly 40 hex characters, without trailing newlines; malformed heads refuse immediately rather than entering the persistence retry budget.
The `evidence.json` manual path also refuses any supplied `item_key` or `key` that differs from `--key`, including null or conflicting aliases, before reading reviewer tokens or posting. Missing-seat events are deduplicated against launch events and remain persisted on dry runs and queue refusals.
Companion records still bind the target when `evidence.json` is present: missing evidence identity cannot override a record's explicit null or different key, and malformed companion records fail closed. Git-config capture refusals also retain validated identity and launch/missing-seat events. The record-only path checks record identity independently of the evidence builder. Manual invocations always require `--key` (including legacy records); omission exits 2 before reading seat files or tokens. Non-dry completed Python dispatch saves also preserve missing-seat and launch events.
`worker-core::writer_result::check_result` runs the mandatory Rust file-size
gate before returning a checked result; export rechecks it before content gates,
bundle sealing or publication. A refusal returns `HOLD gate file-size: <detail>`
and no publish/push is attempted. Changed tracked files use the Python CI gate's
1,000-line rule (D-5840), the tighter 728-line `docs/SPAWNER.md` cap, exemptions, binary
detection, splitlines counting and baseline ratchet. CI still runs unchanged `tools/check_file_size.py` over all tracked files.
The adjacent Rust changelog gate in slice S1b uses the run-base merge-base and the CI fragment/skip-trailer rule. It rejects each non-release `CHANGELOG.md` edit, including merge resolutions that lose inherited additions or invent lines (ordinary merges preserving parent edits pass); only a nonempty `Release:` final-paragraph trailer permits that commit to edit the ledger. Failures return `HOLD gate changelog: <detail>` before export or publish/push when an entry is required. Doc-only and empty commits do not require fragments or skip reasons, but the release restriction still applies.
The S1c Rust docs-map gate reads `.docs-map` from the committed head and compares changed paths over `merge-base(base, head)..head`. Each matching rule needs at least one mapped doc in that range; failures return `HOLD gate docs-map:` with unmatched `source -> doc` pairs before export/content gates or publication. Missing maps pass; malformed rules/dates hold. `# enforce-after:` begins enforcement inclusively on that local calendar date (earlier missing-doc matches do not hold); entries have no expiry syntax. CI retains its stricter union of merge-base and head policies, so removing head rules cannot disable CI enforcement. Shared JSON cases exercise Rust/Python parsing and glob parity.

Plain `ps` and its `--all-hosts` alias share the MCP merged listing, normalize configured host labels, and preserve fixed failure reasons with bounded exception-class and SSH-exit metadata. Doctor checks configured source directories in parallel (see [cross-host ps](spawner-ps.md)).
`plangraph-spawn ps --local` lists the run records on the current host without querying configured SSH hosts. The feeder uses this option to look for a matching admission within the remaining launch deadline when a launch receipt is unreadable.
Denied-tool OpenCode reviews exiting 1 preserve exact final verdicts from pending text without a stop frame, but not after an explicit non-stop finish; other transport-completion checks remain strict.
Isolated OpenCode Go reviews accept credential rows with `active = 1` (legacy)
or `active IS NULL` (v2 in use), never `active = 0`. Only the most recently updated
eligible row is copied; ties prefer the most recently created row, then the smallest
credential ID. This selection also applies to mixed legacy/v2 stores. A failed query or install reports
`no row / inactive or store error`, not a login instruction; credentials stay out of logs and events.
### Doctor host source checks

See [doctor checks](operations/spawner-doctor.md). To check Omnigraph health and read the plangraph project hub, run `python3 -m plangraph.spawner.doctor --memory-probe` with `og-memory` on PATH, `OG_MEMORY_BASE_URL` set to the graph route, and `OG_MEMORY_TOKEN_FILE` set to a private token file. See [queue](operations/spawner-admission-queue.md) for session names and the admission window, and [land-go](operations/spawner-land-go.md) for landing a batch on a GO row.

On Linux, doctor and MCP skip Windows-mounted PATH entries (see [doctor checks](operations/spawner-doctor.md#linux-tool-search)).

## Spawn by card
Fleet sessions disable Superpowers with launch-local `--settings` on Linux and Windows; attended argv and user config stay unchanged. See [session stop and Linux tool cleanup](spawner-sessions.md).

CLI and overflow admission use the worker-core memory rule:
`effective_free_mb - reservation_mb >= mem_floor_mb`, with MemAvailable as
free memory and `warmup.ramp_mb[role]` as the reservation (an unknown role
uses that host's largest positive ramp). Live run/writer counts never limit
admission. Overflow ranks hosts by free RAM above their floor. A missing or valueless `MemAvailable:` line raises `ValueError` (pre-push workers then size from CPUs).
Admission reads `caps.mem_floor_mb` and `warmup.ramp_mb` for each host
from the worker-core hosts registry (`$XDG_CONFIG_HOME/plangraph/hosts.json`,
or `~/.config/plangraph/hosts.json`), the same location used by fleet-sync.
Local identity is `PLANGRAPH_HOST_NAME` when set, otherwise registry `self`;
IDs and aliases resolve case-insensitively. The registry also supplies SSH
routes, eligible roles, and the `public_repos` list of approved repository
IDs (default `plangraph`). A public repository is matched by its Git common
directory, so a linked worktree at any depth counts as the registered
checkout it belongs to. A host takes remote work only with `remote_placement: true`. Missing registry caps exclude a host from overflow. Local admission uses
conservative defaults of floor 3000 MB and role 2048 MB when the registry is
unavailable. The independent OOM guard (D-5057/D-5075) still applies.

Native Codex writers and reviews with a `diff_ref` compare ready hosts. A review can move
when its explicit cwd names the diff source. An enabled registry worker then checks
freshness and launches from a disposable checkout at the reviewed head with no Git remotes.
Native reviews that need a private freshness proof stay on the owning writer's host.
Each candidate must meet its memory floor and role reservation. The most free RAM above
the floor wins, with `placement_fallback` hosts considered after the ready workers.
A host whose `roles` list no development role, or whose `max_runs` is zero,
orchestrates: it takes an implement, review, research, judge or check role only
after every connected worker refuses. That local fallback is recorded with
`local_fallback_no_remote; refused: <host>: <reason>; ...` so the decision row
names every refusal.
Spawn records carry `placement` with `host`, `reason`, and `free_mb`. Route planning accepts
a placement snapshot. Other eligible spawns try SSH overflow when local admission refuses.
Dry runs launch nothing; a workspace review's dry run still records the `placement` host. Private or unknown repositories stay local; a local benchmark database does not keep a spawn local.
Repository-required reviews that use the existing checkout apply orchestration fallback
health thresholds. In-worker native reviews with a disposable checkout can run locally
without host registration if worker placement is allowed and the host meets disk and RAM limits.
Native writer capacity and its queue are described in [placement rules](placement-rules.md).

Named hosts, the host launch policy, explicit overflow and the remote launch
(receipts, commit transfer) are in
[remote placement](operations/spawner-remote-placement.md).

Install the package on each host, then use `python -m plangraph.spawner.cli`
(or `python tools/plangraph-spawn.py` from a source checkout). No central keeper
or Temporal service is required for this slice. **Grok and Muse:** `omniroute-grok-4.7` uses `omniroute/gc/grok-4.7` for review only (catalog `grok`, seat `xai`) and remains manual-only. D-5113 admits Muse routes automatically unless policy excludes them; their catalog family is `muse` (seat `meta`). Explicit `--leg` picks still need an audited `--override-reason` of at least ten characters; host checks still apply. Runtime rows derive from `DEFAULT_LEGS`, not AA seeds. Routing carries qualified catalog tiers through utility inputs and CLI JSON, retaining declared tiers when no qualified row exists. `plan_spawn(catalog_rows=...)` injects the same snapshot for tier projection and admission. Free precedes subscription and paid even with partial benchmarks; no new family preference list is added. An `agy/` effort-model override resolves to its explicit effort leg even when a routed leg shares that model.
```bash
python -m plangraph.spawner.cli route --card @card.json --role implement --json
python -m plangraph.spawner.cli spawn --card @card.json --role implement "Implement the card"
python -m plangraph.spawner.cli spawn --card @card.json --role review --review-of run-ID "Review"
python -m plangraph.spawner.cli ps
python -m plangraph.spawner.cli result run-ID
```
Cards may also be inline JSON; `spawn --prompt-file FILE` replaces the prompt argument for prompts over the argv limit; it reads UTF-8, strips a BOM, and a bad file exits 2 with a `prompt_file_*` or `prompt_input_*` refusal. `card.context` (`path:start-end` slices, at most 64) is inlined as a CONTEXT PACK for inline-only legs (cap `PLANGRAPH_CONTEXT_PACK_MAX_CHARS`, default 60000; built once per spawn, each slice file read once and passed through `redact`; a secret-looking name, a `.git` part or an untracked file is skipped with a `context_path_refused` warning; with entries, no git work tree, a symlink loop or too many entries refuse the spawn (without entries a failed listing only adds `big_file_scan_skipped`); a range past the end of the file adds `context_range_past_eof`) and a brief naming a 400+ line file without a slice adds a `big_file_unsliced` warning (D-3622, D-3649). `route --leg-scores` adds the catalog intelligence of each routed leg; `--state PATH` precedes the verb; otherwise
`PLANGRAPH_SPAWN_STATE` or the XDG plangraph state directory is used.
`spawn --cwd PATH` or card `cwd` selects an absolute existing Git checkout;
relative, missing, non-checkout and conflicting flag/card paths are refused.
Without either, the caller's cwd is unchanged. The selected path is recorded in
`record.cwd` and passed to the runner; `completion.head_sha` is that checkout's
HEAD at completion; a review without its own checkout (the spawner's default cwd, or never launched) reports its diff_ref head or none (`notify.reviewed_head`). Review records also carry it as `head_sha`, and `seat_verdict --head` checks it even when response artifacts are present. Python review dispatch records the brief digest and the serving attempt's response finish reason for [train delta admission](landing-train.md), and witness routing checks the [rendered gateway provider](opencode-gateway.md).
An implement run can place an explicit cwd on a ready registry worker when the cwd belongs to a registered public repository and the worker has remote placement enabled. The controller bundles commits missing from origin, pins the selected HEAD, and starts a fresh worker worktree from that commit. Commit any local changes first or use a `native-codex` card. The controller records the reason if it has to run the work locally. On completion, the placed receipt reports `head_sha` and `fetch_cmd` for fetching the result from the worker. Remote placement checks every contributing repository against the public allowlist. A supplied `diff_ref` requires `repo`. Run worktrees retain `selected_cwd` for fresh attempts and fixer continuations even after the parent's attempt is pruned; legacy records recover the service's default checkout. Cwd must be a checkout root with a committed HEAD and is stored as its resolved absolute path. Validation runs once off the async loop; checkout Git operations ignore repository redirects, injected config parameters and alternate object directories.
`--dry-run` plans without a child. Spawn returns a `wait_cmd`:
`plangraph-spawn wait RUN_ID` (add `--timeout SECONDS`; omit it to block indefinitely). It names the command that runs on the spawning host: the checkout's executable `tools/plangraph-spawn` by absolute path, else `plangraph-spawn` on PATH, else `python3 -m plangraph.spawner.cli`.
Never use `pgrep -f` wait loops, including in writer/seat briefs: they can match
the waiting shell itself. Wait reads atomic run records, not process names;
its timeout stops waiting, not the writer. Process waits use `plangraph wait-pid`
(exact `--pid` or `--pid-file`, never a process-table cmdline scan), and
`host_ready` probes non-unit sessions with `plangraph wait-pid --check --pid-file`
for `.pid` targets or exact `pgrep -x --` otherwise.
Set `env.PG_SESSION_UNIT` to a systemd unit, `.pid` file path, or exact process
name (`comm`) to include a session probe. See the
[WSL readiness and rollout notes](host-tools.md#three-host-writer-and-review-rollout).
Migration note: a legacy `overflow-hosts.json` `session_unit` is no longer read; readiness
takes the session from `env.PG_SESSION_UNIT` in the host's registry entry, and without it the
session probe is skipped. Move the old value there, and replace a `pgrep -f` command-line
substring (no longer matched under `pgrep -x --`) with a systemd unit name
(`.service`/`.scope`/etc.), a `.pid` file path, or the exact process name (`comm`).
A queued admission is rechecked for cancellation before placement, removed when a host accepts it, and finalized as failed if admission raises an exception. A native writer waiting for a build host records each worker refusal in its queue entry.
An acceptance needs a `FILES READ:` line naming an opened repository file. Missing file evidence advances to the next leg in the same run, as do quota refusals, including zero-exit CLI refusals. `--no-fallthrough` stops after the failed leg and retains its reason. See [review quota fallthrough](review-quota-fallthrough.md).
Review/seat routes record each failed, limited or not-served attempt with its reason
and try the next leg in the same run, failing only after route exhaustion. Ordinary
failure diagnostics do not book cooldowns, mark legs down or emit LEG_REFUSED; only
recognized availability/quota evidence does. Review `usage_limit:`/`credit_limit:` labels book only when their payload is recognized quota evidence (for example `error: usage limit reached`/`error: credits exhausted`); a Codex `You've hit your usage limit ... try again at <date>` line books every Codex leg until that time (`limited_until <reset>`); a label plus `task diagnostic` does not book. Writer
generic failures keep their stop rule; cancellation, safety refusals and watchdog
terminals still stop immediately. Safety refusal attempts precede provider-stop classification without overwriting distinct terminal reasons; specific unavailable diagnostics outrank generic provider stops. Provider-stop responses pass through spawner redaction before being added to attempts, including safety refusals. OOM wrapper marker lines (including prefixed telemetry) are not failure reasons. A `plangraph_oom` envelope on stderr is recorded only as an event and removed from the captured stderr, so each failed attempt keeps its own reason and a later attempt's OOM line cannot overwrite it.
Plain stdout, including text saying 429, is never provider evidence; `not_served_on_host` and missing-key skips (`missing_key`) are host configuration facts and are never booked as 429 down windows.

### SHA-named run-tree primitive (SPAWNER-RUN-TREE-S1)

Every run works in a detached tree named by the verified `origin/main` SHA; creation, reaping and
pinning are in [run tree](operations/spawner-run-tree.md).
The writer commits to the assigned worktree's HEAD. The supervisor drives review
and any configured push from that HEAD.

Versioned batch briefs render the item specs before the Run values block (see [writer feeder](writer-feeder.md#batch-brief-rendering)).

### Opt-in per-attempt worktrees (RUN-WORKTREE slice 1)

CLI `spawn --run-worktree` / service `spawn(run_worktree=True)` creates a fresh
`attempt-<uuid>` directory before each launch, including sequential fallthroughs
and fixer continuations. The trusted `PLANGRAPH_SETTINGS` JSON/TOML top-level
`worktree_root` config key overrides the per-host default `<state>/worktrees`.
Fetch has a 30-second timeout outside the exclusive **`<root>/.lock`**; the fetched
SHA is pinned before locked dependency checks and `git worktree add`. This exact
lock name is reserved for WORKTREE-REAPER, not held during network waits.
New lanes use the fetched `origin/main` head, never the caller's HEAD. Optional
card `lane_branch` names the branch (default `lane/<run_id>`); `continuation: true`
resumes that existing local branch's tip instead. Card `finished_dependencies`
lists exactly 40- or 64-hex commit SHAs: a new lane refuses with `RunWorktreeDependencyNotMerged`
(`run_worktree_dependency_not_merged`) if any is not an ancestor of fetched main,
including missing commits. Continuations are sequential handoffs, not concurrent
writers on one branch; retained earlier directories must no longer be used.
Git failures become `SpawnRefused` codes: `run_worktree_invalid_branch`,
`run_worktree_branch_exists`, `run_worktree_branch_missing`, `run_worktree_fetch_failed`,
`run_worktree_fetch_timeout`, `run_worktree_base_unavailable`,
`run_worktree_git_timeout` or `run_worktree_create_failed`, without raw Git diagnostics.
The private run record saves `run_worktree: {path, branch, base_sha}` before launch
and retains ordered creation evidence in `worktree_attempts`; `base_sha` is the
attempt's starting commit (main head or continuation tip). A failed fixer creation
records no worktree and a null cwd, never its parent's path. Runner `JobInfo.cwd`,
process cwd and child PWD use that path. With the flag off, cwd is unchanged;
dry runs create nothing. Admission fetches origin's default branch (an `origin/HEAD` that names a branch the remote lacks, as in a clone of a lane checkout, is unknown and the default is `main`) and refuses stale workers and continuations (`base_stale`); a review or judge of a `diff_ref` head is admitted on a lagging checkout or head when that head merges into the fetched origin tip without a conflict (`git merge-tree`; the run records `base_behind`), and refused `base_stale` on a conflict or a failed fetch; a card `base_decision` needs scoped operator proof from the configured decision authority to waive known lag; cleanup removes only unadmitted attempts created by this run and never continuations; detached CLI waits for admission (180-second timeout: `base_admission_timeout`, exit 1); the pre-launch leg probes inside that wait get a third of the timeout each and half in all per spawn (`leg_probe.ProbeBudget`), so a dispatched probe timeout books a probe failure and the spawn can fail over until it refuses `probe_budget_exhausted`; no pg-reap lock sharing is
implemented, and enabling by default and the Rust port remain later slices. A refusal record names the refused card (`card_hash`, and `diff_head` for a `diff_ref`). A failed run that launched no spawner leg (native Codex, an external harness) keeps its own `reason` as `error` instead of the unlaunched legs' `run_terminated_before_leg` label.

Session `launch` uses the same fetched-base admission before preparing launch
arguments, reserving its counter or writing its prompt. A stale checkout refuses
with the spawn `base_stale` reason and leaves only the session refusal audit.
The Python session API and `plangraph_session_launch` accept `base_decision`;
waivers use the same fetched operator row scoped to checkout and origin SHAs as
spawns. Successful session records retain the admission SHAs and waiver decision.

OpenCode gateway runs carry a per-job session tag for every role, including Sol
writers and effort variants. After exit (successful or failed), the parent reads
the response-side gateway call log independently of review tool permissions. Only
a unique admitted model from successful rows for that tag supplies a witness;
missing, mismatched tags, failed rows and unknown model IDs stay unwitnessed. Plain-shell CLI runs share the child URL resolver: environment first, existing config mapping next, then `plangraph/omniroute-base-url` under XDG_CONFIG_HOME or HOME/.config. Unresolvable home directories and unreadable, non-regular or over-8-KiB endpoint files mean unconfigured. Management URLs preserve the scheme, host, port and path prefix, removing only a final `/v1` path segment. The private management-key lookup stays parent-only. Serialized witness failures retain endpoint-not-configured, explicit-direct-MiMo, and no-call-log-row reasons through native telemetry fallback; non-gateway legs keep the native reason.
Model identity admission and call-log row parsing live in `spawner/gateway_models.py`, which maps a call-log provider slug back to the local prefix through the catalog row (`omniroute_id`, [leg state](spawner-leg-state.md)); `spawner/gateway_witness.py` retains compatible re-exports and owns session tagging,
transport and witness orchestration. Admission matches exact model segments in the route table, stripping transport
provider prefixes and the registered `cx-` GPT alias prefix. A different admitted
model keeps its family witness and records `served_model_mismatch` with the raw
requested and served IDs, including when an effort variant serves its base model.
A writer child holds the gateway API key and session tag and can submit calls
with that tag. The witness proves the model served for tagged gateway calls;
it does not prove independence from the child or bind a response to its answer.
The management log credential stays in the parent. The child-writable OpenCode
store remains review-only request-side evidence.
The provider-state snapshot behind leg routing (`routing_support/quota_snapshots.py`)
reads `/api/providers` with the same parent-only management token from
`routing_support/opencode_render.py::load_token` (re-exported by `gateway_witness`), never with the
gateway client key; without a management
token the snapshot is unreachable (`no_key`) instead of refusing every gateway leg.
Run `python -m pytest -q -s tests/test_gateway_witness.py -k route_table_witness_paths`
to list default and explicit legs without a witness path, including disabled
legs. The check uses synthetic rows, assumes gateway-backed MiMo, and also checks
model-family admission; it never contacts a gateway or reads management keys.

Private `runs/<run_id>/record.json` contains card hash, role, complete plan,
chosen leg, served model/family with witness kind (a structured claude `system/init` model is a native witness; a mismatch with the requested leg sets `served_model_mismatch`), writer family, status, started/ended timestamps,
attempts with provider stop details, job id, pid, and stdout tail. The watchdog recovers the host lifecycle journal before delivering one Keeper attempt per terminal run ID, including runs without a routed leg. Fleet sessions and hand-run harnesses register with the same journal. See [daily attempt coverage](stall-watchdog.md#daily-attempt-coverage) for fleet-wide reporting. Rust review seat evidence exports `tested` from the standalone `TESTS:` report.
These records are the only source for `--review-of`; unknown ids refuse. Supervisors start in their own systemd user scope (`cli.scope_argv`; `PLANGRAPH_SUPERVISOR_SCOPE=0` opts out) so a caller's handoff does not end the run, and record `supervisor_pid`; a gone supervisor whose record holds the child's exit keeps that real exit instead of `orphaned`; a route refusal keeps its skip list in `skipped`, not `error`. A run is settled when its saved record has `ended`; `spawn --wait` and `wait RUN_ID` both exit by that record (completed 0; failed, refused, stopped and cancelled the nonzero `exit_code`, else 1) and a bounded spawn returns the running acknowledgement only for `--wait 0` or when the bound ends first. The supervisor reloads the exact saved run (the `run_id` the refusal exception carries), logs one `SPAWN <run> <STATUS>` line (`ALERT` when refused) and sends no second notification: a forwarded native refusal (`origin_receipt`) is announced by the target host only. Linux supervisors record their process start-time token; non-Linux supervisor startup skips the `/proc` import and lookup. POSIX orphan checks attempt the `/proc` lookup when a recorded start-time token is present, even on non-Linux hosts. A reused supervisor pid ends the run as `orphaned` before signaling; matching or unreadable start-time evidence retains the POSIX missing-process check (permission denied means alive). Windows orphan checks return before importing process-stat helpers or signaling.

A dry run records its plan or refusal without publishing a completion.
A Keeper seat admission refusal includes the HTTP status and masked error.
Use `plangraph review` without `--item` for a train review that has no single Keeper binding.

On terminal save of a real run the supervisor publishes a completion per run to
`inbox/parent.jsonl` and the authenticated Keeper sink. Native cards with `parent_session` use that session's inbox. Events
include stable `event_id`, DONE/FAILED/REFUSED/NEEDS_INPUT, run_id, rc, head_sha, leg, reason, detail, next, take_cmd and discard_cmd. `PLANGRAPH_SPAWN_ITEM` names the keeper item. The process that creates a run record fixes its spawning session once (`notify.annotate_parent`): `spawn --parent-session NAME` (passed on as `PLANGRAPH_SPAWN_PARENT_SESSION`), else the caller's `FLEET_SESSION_NAME` (the MCP stdio server inherits its session's). The record keeps `parent_session` and `parent_role` (`<role>-NNNN` minus the counter), and the completion is also appended as one row to that session's fleet inbox `<fleet state>/inbox/<role>.jsonl` (`$FLEET_STATE_DIR`, else `~/.local/state/fleet`), which `fleet_inject` and `resume-digest` show: `FAILED <run> leg=<leg> reason=<reason (detail)>; next: <step>` (DONE, FAILED, or BLOCKED for NEEDS_INPUT; marker `session.delivered`). Without a known parent the record carries `parent_warning` and the completion goes to `inbox/parent.jsonl` only. Terminal run records are the
durable retry journal. The pluggable `deliver(recipient, event)` sink can bridge
a fleet bus. The default keeper sink uses the spawner-role `record_run` API;
it does not close items or bypass the keeper's authorization checks. Itemless completions still reach `inbox/parent.jsonl`; the keeper marker records `not-applicable: no item` regardless of transport configuration. Silent-run alerts persist in `watchdog/alerts/*.json` as `kind=stall` with `stalled_at` and `noticed_at`, while bridge outbox events keep `kind=completion`. See [stall watchdog operations](stall-watchdog.md) for pre-dispatch alerts, child CPU sampling, and container ownership.
`PLANGRAPH_SPAWN_NOTIFY_CMD` optionally names an argv-style command (no shell);
it receives recipient as its final argument and event JSON on stdin. Consumers
must deduplicate by event_id: external delivery is at-least-once across crashes.
Failed hooks are logged and retried on re-save; local inbox replay is idempotent.
`PLANGRAPH_SPAWN_RUN_TIMEOUT` optionally bounds execution in seconds; reviews share one run deadline across all legs and prompt preparation (writers retain per-child limits); unset gives a 25-minute review cap, while empty means no review-specific cap (the ordinary 90-minute maximum still applies); internal `max_s: null` limits have no deadline;
expiry kills its process tree and records rc 124 with FAILED completion. The [review deadline warning and replacement rules](spawner-operations.md) govern seats that are still running or finish without a verdict.
Terminal stall/timeout records preserve their outcome and events even without a watchdog event (`watchdog: null`). A provider stop leaves the harness status and exit code unchanged (completed with exit 0 stays completed), adding `provider_stop` only when no reason exists and the stopped leg's own coverage slot names a seat group, preserving it in the attempt and unfilled-slot error while leaving completed non-seat reasons unset and tolerating empty, absent or non-dict coverage entries. Review run records carry the watchdog deadline as `expected_end`. Without a numeric cap, it records the ordinary 90-minute maximum for late review reporting.
Mixed seat/non-seat coverage never resolves a seat to an unrelated chosen leg. The detached supervisor must survive the child; killing the supervisor itself
requires a future recovery service. This interim event contract carries over to
the later Temporal implementation (also covers FLEET-STATUS-HOOK).
Writing run roles (implement/fix) guard shared .git/config against in-place mutations (e.g. core.autocrlf), restoring original bytes and failing the run if changed. The spawner kills only the process tree it started: the root is proven ours at spawn (direct child, own group; or Job Object member), a snapshot of its descendants is taken before any signal, and a kill is verified (up to 10 s). Survivors fail the run with reason `kill_incomplete` (event `kill_incomplete`, `survivors` pids): no fall-through leg, no second writer. Runs use argv exec only (no shell wrapper), enforced by a static guard test.

Slice 1 cancellation with survivors ends the run as `failed` with reason `kill_incomplete` and never publishes `cancelled`; already-terminal cancellation results keep their status and exit code. Leg probes track spawned job IDs (not shared working directories), wait at most five seconds per launch/cancel/monitor cleanup operation, and attempt every owned job even after an error. Incomplete cleanup retains the temporary directory and reports the error. A canceled probe propagates cancellation after cleanup, with any cleanup error as the cause. `setsid` containment and periodic reaping are not implemented yet.
`--model`/`--leg` require `--override-reason` of at least ten characters,
audited through `routing.hand_picked` to `spawn-overrides.jsonl`. A pinned plan keeps the route's other eligible legs behind the pin, in route order and without the route's excluded families (`liveness.pin_fallthrough`), and carries the route's `agy_quota_states`; a pinned leg that ends on a harness limit or another unavailable reason falls through to them like a routed leg (a provider stop too); an ordinary failure, a review crash or a missing verdict included, ends the run on the pin (`exit_outcome.dead_leg`). Admission skips a pinned leg whose leg state is limited or down (a real 429 or harness limit inside its reset window outranks a later provider-probe pass): the run records a `skipped` attempt and plan skip for the pin and starts on the route's first leg, and the spawn is refused when the route has no other leg. `--leg-only` (or `--no-fallthrough`, MCP `no_fallthrough`) keeps the strict single-leg plan and refuses a dead pin; `--leg-only` without `--leg` or `--model` is refused.
The Mimo path fence still applies to overrides. Review seats: [spawner-seats.md](spawner-seats.md) (D-3198).

CLI `probe --leg ID` / `probe --all-writers` / `probe --all-reviewers` (`--timeout S`, `--json`) and MCP `plangraph_agent_probe`: [liveness and env knobs](spawner-leg-state.md) (`PLANGRAPH_LEG_DOWN_S`, `PLANGRAPH_LEG_PROBE_TIMEOUT_S`, `PLANGRAPH_LEG_PROBE_TTL_S`). A named Hydrogen probe checks its review transport and requires the reply `OK`. AGY review streams without a result record `no_verdict` and retain the transport reason. Scheduled review probing (`deploy/systemd/plangraph-review-probe.{service,timer}`) runs `probe --all-reviewers` (routed review legs only) with a tiny `OK` prompt and the selected catalog leg. A scheduled failure books a retry time and exits 1 on the first failed sweep. A known outage waits for its retry time and leaves the unit green until another leg newly fails. The sweep runs Codex legs in a disposable git repository, records an AGY `RESOURCE_EXHAUSTED` reply as a limited leg eligible for its scheduled quota probe, and triggers `pg-spawnd check-manage-key` to emit one probe-time `missing_manage_key` alert without refusing calls. Codex writer probes use `workspace-write` and include the disposable checkout's `.git` directory. A sandbox-blocked commit reports a probe defect without recording a leg event.

Review manifests bind a base and head to ordered file and hunk scopes. The
`review_parts` policy defaults to 400 changed lines, 12 files and three attempts
per part. `legs.<id>` can override each limit. Inline prompts also obey the
existing byte and request limits.

Split review requests use the running spawner's seat admission. Reviewers read
their assigned patch from an ignored file in the review checkout. The spawner
saves attempt identities before launch and keeps a usable verdict for each part.
The `pg-spawnd review-parts` transport reads a pinned request from standard input.

A split review receipt counts only when the two required families independently
accept every manifest scope. Landed approvals carry the joined receipt and
preserve the child run identities.

Integration scopes list changed contracts with cross-scope and unchanged
readers, with at most 150 edges per scope. The reviewer verifies references
found through text search when the pinned index is incomplete. A witnessed
integration run becomes the legacy receipt anchor after the complete join.
Launch and probe use the shared harness resolver to discover `~/.local/bin` and local NVM Node installations in descending version order. With a bare system PATH, user install directories precede system directories. With a customized systemd service PATH, the resolver keeps the inherited order and appends missing user install directories. A missing harness reports `host-not-ready` without booking a leg event. If every selected harness is missing, the probe CLI exits 3. Probe timeouts must be finite and strictly positive; TTL remains nonnegative (zero disables ordinary automatic probes, not snapshot-error recovery). Invalid settings refuse before probe state writes, and CLI parameter refusals are JSON `ParameterRefused` with exit 2. Timeout errors name `--timeout` for an explicit CLI argument, `timeout_s` for a direct probe argument, or `PLANGRAPH_LEG_PROBE_TIMEOUT_S` for the environment. CLI and MCP probe refusal handlers catch only parameter-validation errors, not internal `ValueError`s. Spawn-call exceptions report probe infrastructure failure and never book leg liveness. `src/plangraph/spawner/leg_probe.py:before_launch` retries snapshot read errors once, then probes before admitting/skipping; failed-probe reasons retain the probe's own cause; only an empty or `unknown` reason is recorded as `leg_probe_failed` (`host_not_ready` for a missing host binary), never as `unknown` (run-e99aae2287e541b48886d0f04e46c37e). See [snapshot recovery](spawner-leg-state.md#snapshot-read-errors-slice-1). Snapshot HTTP 401/403 is an `auth_refused` skip (gateway URL and `PLANGRAPH_PRINCIPAL`, no credentials), not retried or probed, and `not_listed` is likewise a skip without a probe for OpenCode legs. Native launch admission reads leg-state health for every harness and refuses a recorded-unhealthy leg with `leg_unavailable` before launch preparation; Codex admission uses the selected harness's availability scope, with OpenCode fallback when the host lacks the Codex client; the default hung-leg sampler and cancel read the persisted `pid_start`; see [leg state](spawner-leg-state.md). A writer probe passes only on the expected commit with `ok.txt` and a job that completed with exit code zero ([writer liveness](spawner-leg-state.md#bounded-writer-liveness)).
The host-ready sweep runs the target host's OpenCode listing and a tiny review call for each listed active leg. It publishes the hourly sample under `served_legs` in that host's readiness record and prints the count and failure reasons in the served-legs digest. Placement skips hosts with a fresh refusal for the selected leg. Routing on a host also consumes its own sample. OpenCode reports a managed-service port collision as `managed_service_port_conflict`. `python3 -m plangraph.spawner.host_ready --served-legs` runs the measurement on the current host.

A closed MiMo or OmniRoute launch listener is reported as `gateway_unreachable` before the snapshot recovery path can launch a probe. Probe and quota bookkeeping use the harness-aware leg key. AGY model and account scopes, the OmniRoute pool snapshot and reset policy, and fresh launch admission are documented in [leg state](spawner-leg-state.md#agy-quota-scope). A missing or unreadable quota snapshot does not block routing. A silent gateway leg is checked against the call log (`sessionTag`) after 60–90 s; a logged quota error ends the run (exit 7) so the next leg can run. AGY refusals are read from harness output.
Shared Cargo acquisition waits up to five seconds on the target's sibling lock, clipped to the probe deadline. Cargo receives the configured target path, and lease acquisition resolves its parent to select the physical lock. The lease falls back to the configured shared target when the child environment supplies no target. Python launchers obtain Cargo settings from `plangraph rust-build env` and keep their inherited settings when the executable is unavailable or refuses the command. Late delivery records any available lock identity in local evidence before releasing the handle. Admitted workspace reviews keep their isolated target and build directory.
`cargo_lease_timeout` and `probe_pre_dispatch_timeout` end the attempt with local timing evidence and leave provider liveness and quota intact. Dispatched probe failures retain a scrubbed excerpt of the last 400 stderr characters. A `running` record
on the same model/harness with a nonempty `live.log` grown within
`LIVE_RUN_WRITE_WINDOW_S` (120 seconds) overrides only the probe failure:
`probe_failed_leg_serving` records the diagnostic without a retry/down-until
time and does not block dispatch. Stale, empty or missing logs do not override.
Real quota/usage-limit evidence from `exit_outcome` still books the leg down;
serving evidence never clears that provider signal. Probes share the owning
service's resolved state directory, with no environment fallback; pre/post size
snapshots reject touches of old logs, truncations, replacements and read races.
Only the explicit stderr excerpt extends the legacy 300-character reason bound.
Ordinary probe JSON omits `state`. Quota-skipped legs appear in `limited_legs` and retain their `skipped: limited` rows. The CLI exits 0 when all attempted probes pass, including when all legs are quota-skipped, and exits 1 when a probe fails. A failed agy or Codex review leg whose output is a usage-limit reply is booked limited with the reset time the message names (the store's fallback window when it names none), never as a failure. A spawn that pins a client resolves a model served by two legs to the leg of that harness.
CLI `launch-spec` (placement R6a-3d; nothing calls it yet): one JSON request on stdin, one launch spec on stdout (argv, cwd, the complete child env, stdin, warnings, events) for pg-spawnd. For GPT legs, `leg.harness` carries the route's Codex or OpenCode selection into launch preparation. Optional request `leg.explicit` must be boolean: only `true` permits document review without `diff_ref`, absent/false still refuses. The adapter reuses the spawn prep and never launches. Exit 10 reports a missing native Codex review client, exit 2 gives one redacted refusal line, and exit 1 gives the internal error type.
MCP `route`, `spawn`, `ps`, `result`, `status`, `cancel` (with `plangraph_agent_` prefix) share these records. Spawn requires
`card` and `prompt` in its schema; model_or_combo requires override_reason.
Result/status/cancel accept `run_id`; legacy job-id operations remain available.
MCP `spawn`, `status`, `result`, and `cancel` return receipts of at most 40 lines by default. A receipt includes the run ID, status, host, leg, reason, head, wait command, and record path when available. Pass `verbose: true` for the full record. The CLI returns full JSON. MCP `ps` lists all running and queued runs and the newest 20 ended runs, with `total` and `omitted` counts.
An implement brief that opens with the batch-writer skill uses it for the writer prompt. Generated batch briefs can also identify themselves with their Items and Run values sections.

Run `plangraph host-run` from the orchestrator or a worker-placed run. Inside a Codex workspace-write sandbox, it exits before starting SSH because the sandbox remaps the owner of the system SSH configuration.
After the Python MCP source changes on disk, the session reloads the planner code in place (on `route`/`health`, and every `PLANGRAPH_MCP_RELOAD_S`=60 s while idle; running jobs keep their runner and tasks). `python3 -m plangraph.spawner.mcp --served-sha` lists every running session with the sha it serves (exit 1 if none, any unregistered, or any not on the checkout head); `health` shows `served_sha`, `checkout_sha`, `route_reload_error`. Reconnect before a probe or a run or session; status, result, steer and cancel stay available.
No JSON-RPC notification is answered or dispatched. A reply over 8 MiB becomes a `ReplyTooLarge` error (code -32000, same request id); stdio keeps serving.
Only actual probe results write liveness state. Gateway adapters call
`runner.provider_response` with actual captured responses.

Runtime path: `src/plangraph/planner/routing.py` is the only module allowed to
import `plangraph.spawner` at runtime; the boundary is enforced by
`tests/test_spawner_import_guard.py`. Selection runs without a feature flag.

### Card-driven routing core

`planner.routing.plan_spawn(card, role="implement"|"review"|"orchestrate"|"research")` applies the
canonical `route_card` eligibility and tier rules to role-tagged `DEFAULT_LEGS`.
The declared `WRITER_ORDER` starts with Sol medium, Astra, then agy Hydrogen high. Hydrogen medium serves read-only tools review in agy plan mode. Plain Sol is explicit-only. See [implement route defaults](routing.md) and [research routing](routing.md#research-routing).
Other roles and the remaining implementation fallbacks put eligible free inputs before subscriptions and paid inputs (D-5092). Catalog cost tiers project onto registered legs without changing their roles, safety exclusions, or family metadata. Sonnet, main's Opus registration, high-effort Opus, gateway DeepSeek/Muse, personal Argon, and Big Pickle remain registered (D-5113). Grok's manual-only gate, both Zen free legs' exact permanent D-4196/D-3828 disables, and Qoder's stop remain enforced; Muse retains main's implementation/review/orchestration admission, and Big Pickle retains its GLM family. Sonnet high serves research as well as its D-6652 review and writer roles, high-effort Opus serves review and research, and medium-effort Opus retains review/orchestration. Automatic Claude-family implementation is limited to the D-6652 Sonnet fallback. Explicitly audited effort-variant writer picks remain available.

`plan_spawn` shares one catalog snapshot for admission and tier projection.
Callers may supply `catalog_rows` explicitly for deterministic offline planning;
an empty snapshot uses the registered leg tiers and still rejects unknown models.
Exact-order tests pin this input and isolate benchmark discovery from host files. Role-neutral keeper routes over the default table retain main's D-3828 readiness admission; S5's implementation fallbacks apply to role-bearing routes, not readiness. Custom tables remain explicit inputs.
Review ordering preserves main's cost-first, per-leg measurement gate: measured rows precede missing rows within the same tier; unmeasured rows retain MiMo's existing role preference and Haiku's last-within-tier fallback. Provider-qualified tier identities win over unrelated bare names. Neither Haiku nor a measured paid row crosses a cheaper tier. A no-verdict model (`opencode-go/qwen3.8-flash`, D-3225) is never a seat. A review without a writer family refuses (D-1533). `--exclude-family` names the excluded (writer) family (`--writer-family` is a deprecated alias); a card `diff_ref` head `Writer` trailer adds its family and refuses a leg of it. The `claude` harness (Haiku review leg, D-3605) runs with an allowlisted env (`claude_env.py`: HOME, PATH, PWD, locale, XDG_*, proxies, `CLAUDE_CONFIG_DIR`, `CLAUDE_CODE_SHELL`; every other variable is dropped whatever its case; sessions and runs get `CLAUDE_CODE_SHELL=/bin/bash` on POSIX hosts via `with_agent_shell`, and `spawner doctor` fails `claude_shell` on a host whose sessions still run zsh), and a host without the `claude` binary skips the leg as `harness_missing: claude` (D-3649). Native Claude Sonnet-high reads and books its own subscription quota, separate from agy Sonnet; CLI review quota results include the serving harness. A finished claude run's stdout (the record's `stdout_tail`) is the final text of its stream-json `result` event (else the last assistant text), so `tools/seat_verdict.py` finds the `VERDICT:` line; the raw stream is kept as `claude-stream.jsonl` beside the run's `live.log`, which still carries the raw activity feed. Train delta reviews derive their writer exclusions from pinned replay objects. See [landing train review](landing-train.md).
Claude 5.5 and effort-variant legs (operator 2026-11-09): `agy-claude-{sonnet,opus}-5-5-{low,medium,high}`
(agy harness, review and implement), Hydrogen high and medium are enabled, unwitnessed (see retirement below),
`cx-gpt-6-luna-{low,medium,high,xhigh,max}` (inline-only review), and
`cx-gpt-6.2-sol-{low,medium,high,xhigh,max}` (implement).
The AgY Sonnet variants stop at high and the Codex effort variants stop at max.
Except Sol medium, these effort variants and plain Sol live in `EXPLICIT_LEGS`, not
`DEFAULT_LEGS`: an audited `--leg` or model override spawns them. Claude never enters
automatic implement routes. `SpawnService.route` appends explicit-only legs to
the plan as `explicit_only` skips, so `route` shows them; `plan_spawn` itself does not list them. A Claude leg is claude-family: the fence refuses
it for a claude writer, given or via `review_of`; with mixed writers the D-3084 per-part rule
admits a seat that covers another writer part. The Claude and sol-effort writers are
`EXPLICIT_WRITERS`; explicit implementation admission uses each registered leg's roles. The catalog spelling
`agy/<model>` (MCP `model_or_combo`) resolves to a seat-capable agy leg holding the bare model, never an orchestrate-only alias. A cx
effort model is not declared in the AutoOS root opencode config, so `render_gateway_providers`
adds `providers.omniroute.models["cx-<m>-<effort>"]` (`modelID` `cx/<m>-<effort>`, the base
model's limit) for that run only; without it opencode answers `provider.no-route`.
Leg notes ("after its Friday-evening reset") are static text: availability is the leg state (`limited` after a provider stop), not a schedule.
Two review seats must differ in family from every writer and each other; an impossible fence returns fewer seats and an explicit plan error, not a fallback. Route slots are planned, final only after dispatch. Seat-group answers and each run's `plan.review_seats` / `plan.seat_coverage` follow `chosen_leg`, including cross-family fallthrough; exhausted slots report `distinct_family_unavailable` with attempt reasons. Whole canonical families (including alternate legs) are reserved per slot and resolved identities are checked again on save and group publication. Routes explicitly name an anthropic second family; see [seat records](spawner-seats.md). The existing `spawner/seat_artifact.py` owns resolved-slot metadata and final review-evidence publication, separately from seat dispatch; retaining its name avoids introducing a new Python module.

Automatic native workspace reviews use the spawner's seat-group response. An exhausted
seat can switch to another eligible family after timeout or stall. Its attempt stays
in the receipt and each automatic workspace seat gets up to 20 minutes within the
run's wall limit. A pinned review uses its one requested leg. When a smart seat
is replaced by a pair, the native writer evaluates both completed records against
the requested head, the assigned families and the reported served identities.
An incomplete pair cannot approve the head. Deferred review retains the group ID
and re-reads both records when the spawner settles them.

An explicitly supplied `benchmark=` mapping (model or leg id to resolver metric
row), or sequence of rows with `model_id`, ranks measured legs only inside their
existing tier. Legs without rows go **last inside their tier**, retaining their
relative operator order. `plan.gaps` (also in `to_dict()`) records each missing
role-policy leg with its leg ID, model and reason. Reasons name each gap, including legs filtered by eligibility or provider state.
With `benchmark=None`, all role-policy legs are gaps, `p_source` is `operator-order`, and reasons include `benchmark data absent` and `no benchmark p`.
Strict routing (`--require-bench`) raises `BenchRequired` for a missing required row. The `agy-gpt-oss-120b` review leg is explicitly unmeasured until its exact medium-effort row is available.
It can run with prior ranking in ordinary mode. Strict routing skips it with `benchmark_unmeasured` while routing among the measured legs; an exact row makes it eligible in strict mode.

Operator safety rules and `route_card` tier order come first; U_core permutes measured inputs within a tier for every role, including implement (D-5092). Same-family review inputs keep table order; free inputs never move behind subscriptions. The generic resolver retains its utility/epsilon-band algorithm without a model-name or post-ranking tier pin.
CLI route/spawn and MCP load an existing `PLANGRAPH_CATALOG_DB` (default `~/.cache/plangraph/spawner_catalog.db`), unless `--bench-db`/`bench_db` overrides it.
Route JSON `candidates` exposes each leg's tier, `u_core` (null without a row), `p_source` (`prior`/`measured`), and skip reason/evidence; live limited legs are skipped.

`benchmark_rows_from_db(path)` returns `(rows_by_model_id, errors)` using SQLite
read-only mode and prefers the catalog view by effort and harness. It never creates a database.
Older images expose `catalog_benchmarks` or OmniRoute `model_benchmarks`.
`BENCHMARK_COLUMNS` documents the small column alias map. Missing/unreadable files,
missing tables and malformed model IDs return an empty mapping with explicit errors. Shared default registrations do not change explicit effort-model alias resolution.
Duplicate model rows expose `benchmark_row_count`; the first row supplies metrics. Bare harness model ids also resolve exact provider-qualified benchmark rows; explicit bare rows win, missing rows remain gaps, and the Opus high-effort leg maps to `agy/claude-opus-5-5-high`. No probe latency is treated as a benchmark measurement.

### Required benchmark release/swap gate (D-2576)

Before an OmniRoute image release or swap, check both host database snapshots:

```bash
python tools/bench_gate.py --db workstation.sqlite --db server.sqlite --json
```

Every distinct model in `DEFAULT_LEGS` with an `implement` or `review` role must
have at least one row **in each database**. Output includes per-model counts and
total rows per database as evidence. Exit codes: **0** complete coverage, **1**
missing policy rows (models and database named), **2** unreadable database or
unsupported/missing benchmark table. No data is synthesized or seeded by this gate;
benchmark preparation/shipping lanes must supply the real rows.

`leg_reader=` accepts a store or leg-status callable; card `account` and `combo`
scope live provider and harness quota evidence. `next_leg_after_provider_stop` records
actual 429/402 responses with nonempty provider text and advances to the next
currently eligible leg. Other responses do not suppress a leg. Transport adapters
must supply actual provider responses, never agent output or exit-code guesses.

`hand_picked` always requires an override reason of at least ten nonblank characters,
enforces the Mimo provider fence, and appends an audit JSON line to
`$XDG_STATE_HOME/plangraph/spawn-overrides.jsonl` (or injected `log_path`).
Readiness remains separate in `planner/readiness.py`.

Plangraph Spawner provisions, routes, and supervises autonomous agents across multi-model coding workflows. It combines a local WAL-mode SQLite benchmark catalog, a 5-rung tier priority ladder, fine-grained task complexity and risk measurement, OmniRoute ACP-first execution with full Windows Tailnet environment preservation, cross-family code review isolation, and a JSON-RPC 2.0 MCP server.

---

## 1. Architecture Overview

The spawner pipeline follows a deterministic, layered design:

```mermaid
flowchart TD
    Task["Task Request / Plan Item"] --> Measure["1. measure.py & risk.py\nComplexity Bucketing (S0..S4)\nRisk Evaluation (low, normal, high, critical)"]
    Measure --> Catalog["2. catalog_db.py (SQLite WAL)\n22 Verified AA v4.3.2 Models\nRole Routes: l1, l2-worker, l2-reviewer, l3"]
    Catalog --> Resolver["3. resolver.py\nPhase 1: Hard Gating & Price Cliff Trajectory Buffer\nPhase 2: Core Utility Optimization & Epsilon Lexicographic Tie-Breaker\nCross-Family Review: writer != rev1 != rev2"]
    Resolver --> Clients["4. clients.py\nOmniRoute ACP-First (base URL from config / PLANGRAPH_GATEWAY_URL)\nWindows SystemRoot Preservation (D-2090 BUG-B)\nEnvelope Headers: X-OmniRoute-*"]
    Clients --> Runner["5. runner.py & mcp.py\nAsync SpawnerRunner Pool (spawn, status, steer, cancel)\nResponse Telemetry: Selected-Model / Family\nJSON-RPC 2.0 MCP Server"]
```

---

## 2. Risk Assessment & Complexity Telemetry

Plangraph measures task write sets and repository signals to deterministically classify complexity and risk:

```mermaid
flowchart LR
    subgraph Signals["Repository & Write Set Signals"]
        Diff["Git Diff / Paths"]
        Lines["Modified Line Count"]
        Mods["Distinct Modules"]
        Fanout["Import Fanout\n(Scoped AST / Blocklisted Grep)"]
        Tests["Test Coverage Check"]
    end

    subgraph Complexity["Complexity Classification (measure.py)"]
        S0["S0: Trivial / Pure Docs (<= 20 lines, 1 file, 0 fanout)"]
        S1["S1: Small Module (<= 80 lines, <= 2 files, fanout <= 2)"]
        S2["S2: Standard Task (<= 250 lines, <= 5 files, fanout <= 5)"]
        S3["S3: Multi-Module (<= 12 files or fanout <= 12)"]
        S4["S4: Cross-Cutting Architectural (> 12 files or fanout > 12)\nDecomposition Trigger: should_decompose = True"]
    end

    subgraph RiskEval["Risk Evaluation (risk.py)"]
        Low["Low Risk: S0 / Pure Docs\nI_min = 37.5, Reviewers = 0..1"]
        Normal["Normal Risk: Tested S1..S3\nI_min = 44.0, Reviewers = 1"]
        High["High Risk: Critical Paths / S4 / Untested S2+\nI_min = 46.0, Reviewers = 2"]
        Critical["Critical Risk: Auth, Crypto, Policy, Security\nI_min = 50.0, Reviewers = 2"]
    end

    Signals --> Complexity
    Complexity --> RiskEval
```

### Complexity buckets and symbol fanout

See [complexity buckets](operations/spawner-complexity-buckets.md) for the S0 to S4 bucket matrix and the ubiquitous-symbol blocklist of `measure.py`.

---

## 3. Two-Stage Mathematical Routing Algorithm (`resolver.py`)

Model selection is governed by a unified two-stage lexicographic optimization algorithm that decouples intelligence ramps, protects against price cliffs, prevents throughput distortion, and avoids double-counting prompt caching benefits.

```mermaid
flowchart TD
    Candidates["Candidate Models (from SQLite / Combo)"] --> GateContext{"Phase 1 Gate:\nContext >= need_tokens?"}
    GateContext -- No --> Drop1["Rejected"]
    GateContext -- Yes --> GateCliff{"Phase 1 Gate:\nneed_tokens * tau_role <= price_cliff?"}
    GateCliff -- No --> Drop2["Rejected (Price Cliff Buffer Guard)"]
    GateCliff -- Yes --> GateIntel{"Phase 1 Gate:\nI(M) >= I_min?"}
    GateIntel -- No --> Drop3["Dropped (or relaxed if empty)"]
    GateIntel -- Yes --> Stage1["Phase 2: Calculate U_core(M)\nU_intel(M) - Cost(M)*gamma - Burn(M) + W_tier(M)"]
    Stage1 --> FindMax["Find U_max = max(U_core)"]
    FindMax --> EquivBand{"Filter Equivalence Band:\nU_max - U_core(M) <= epsilon?"}
    EquivBand -- No --> RankLower["Ranked in lower priority bands"]
    EquivBand -- Yes --> TieBreaker["Stage 2 Lexicographic Tie-Breaker:\nSort top candidates by Speed(M) tok/s"]
    TieBreaker --> Winner["Selected Optimal Model M*"]
```

### Phase 1: Hard Gating & Price Cliff Trajectory Buffer

Every candidate model $M$ must satisfy three hard gates:

1. **Context Capacity**: $\text{Context}(M) \ge \text{need\_tokens}$
2. **Multi-Turn Price Cliff Trajectory Buffer**:
   To prevent multi-turn tool calling loops from crossing catastrophic pricing thresholds (e.g. Anthropic Claude Haiku 100K token price cliff), `need_tokens` is scaled by a role-specific trajectory factor $\tau_{\text{role}}$:
   $$\text{Trajectory Tokens} = \text{need\_tokens} \times \tau_{\text{role}}$$
   $$\text{Gate}_{\text{cliff}}(M) = \begin{cases} \text{Pass} & \text{if } M.\text{price\_cliff\_tokens} \text{ is None or } \text{Trajectory Tokens} \le M.\text{price\_cliff\_tokens} \\ \text{Reject} & \text{otherwise} \end{cases}$$

| Role | Trajectory Factor $\tau_{\text{role}}$ | Rationale |
|---|---|---|
| `implement` / `worker` | **1.5×** | Multi-turn edit-test-debug loops generate significant cumulative context. |
| `driver` / `orchestrate` | **1.3×** | Task dispatch and supervision generate moderate multi-turn context. |
| `review` / `reviewer` | **1.1×** | Reviews read diffs and files with bounded conversation depth. |

*Example*: At 70,000 tokens, Haiku (`price_cliff = 100000`) is rejected for workers ($70\text{k} \times 1.5 = 105\text{k} > 100\text{k}$) while safely admitted for reviewers ($70\text{k} \times 1.1 = 77\text{k} \le 100\text{k}$).

3. **Intelligence Floor**: $I(M) \ge I_{\min}$ for the evaluated risk band.

---

### Phase 2: Core Utility Scoring ($U_{\text{core}}$)

The core utility score $U_{\text{core}}(M)$ balances intelligence, cost sensitivity, quota pool burn, and subscription priority:

$$U_{\text{intel}}(M) = \alpha_{\text{role}} \cdot \left(\min\left(I(M) - I_{\min}, I_{\text{target}} - I_{\min}\right) + \max\left(0, I(M) - I_{\text{target}}\right) \cdot \beta_{\text{excess}}\right)$$

$$U_{\text{core}}(M) = U_{\text{intel}}(M) - \text{Cost}(M) \cdot \gamma_{\text{cost}} - \text{Burn}(M) \cdot 1.0 + W_{\text{tier}}(M)$$

#### Decoupled Risk & Competency Parameters

By decoupling $I_{\text{target}} > I_{\min}$, the intelligence ramp rewards models that reach the target competency level while scaling excess capability according to task risk:

| Risk Band | Min Floor $I_{\min}$ | Target Ramp $I_{\text{target}}$ | Cost Weight $\gamma_{\text{cost}}$ | Excess Weight $\beta_{\text{excess}}$ | Tie Equivalence $\epsilon$ | Reviewers |
|---|---|---|---|---|---|---|
| `low` | 37.5 | 41.0 | 15.0 | 0.2 | 0.5 | 0–1 |
| `normal` | 44.0 | 47.0 | 10.0 | 0.4 | 0.5 | 1 |
| `high` | 46.0 | 50.0 | 4.0 | 0.6 | 0.3 | 2 |
| `critical` | 50.0 | 54.0 | 4.0 | 0.6 | 0.3 | 2 |

#### Role Multiplier ($\alpha_{\text{role}}$)

Role scaling amplifies intelligence gains above $I_{\min}$ for critical supervisory roles:
- `implement` / `worker`: $\alpha_{\text{role}} = 1.0$
- `driver` / `orchestrator`: $\alpha_{\text{role}} = 1.1$
- `review` / `reviewer`: $\alpha_{\text{role}} = 1.2$

#### Tier Priority Weights ($W_{\text{tier}}$)

Guarantees subscription and free pools are prioritized over paid per-token APIs:
$$W_{\text{tier}}(M) = \begin{cases} (4 - \text{rung}(M)) \times 3.5 & \text{if } \text{rung}(M) \le 4 \\ -35.0 & \text{otherwise (unknown)} \end{cases}$$
- `trial` (rung 0): $+14.0$
- `free` (rung 1): $+10.5$
- `credit` (rung 2): $+7.0$
- `subscription` (rung 3): $+3.5$
- `paid` (rung 4): $0.0$

---

### Stage 2: Lexicographic Throughput Tie-Breaker

Linear throughput bonuses in primary utility scoring previously allowed fast models to override up to 18 points of intelligence. Plangraph confines throughput strictly to a **two-stage lexicographic tie-breaker**:

1. Find the highest core utility among surviving candidates:
   $$U_{\max} = \max_{M \in \mathcal{C}} U_{\text{core}}(M)$$
2. Collect the equivalence band of candidates whose utility is within $\epsilon$ of $U_{\max}$:
   $$\mathcal{C}_{\text{top}} = \{ M \in \mathcal{C} \mid U_{\max} - U_{\text{core}}(M) \le \epsilon \}$$
   *(where $\epsilon = 0.5$ for low/normal risk, $\epsilon = 0.3$ for high/critical risk)*
3. Resolve ties within $\mathcal{C}_{\text{top}}$ by verified token generation speed:
   $$M^* = \arg\max_{M \in \mathcal{C}_{\text{top}}} \text{Speed}(M)$$

Candidates with noticeably inferior core utility ($> \epsilon$ points lower) can **never** win solely by virtue of generation speed.

---

### Input Contract, Fail-Closed Rules and Sensitivity

- Numeric inputs are validated before scoring. NaN, +inf, -inf, negative values, and None are rejected with ValueError; a missing intelligence value is rejected with ValueError. A missing or None `context_window`/`context_tokens` falls back to 128000 and a missing or None speed counts as 0 (unmeasured, tie-break only); a present but invalid context window or `price_cliff_tokens` raises ValueError.
- Absent-field defaults (field missing, not None for required numerics): `cost_per_task_usd` 0.20 USD per task, `pool_burn_weight` 1.0, `context_window`/`context_tokens` 128000, speed 0 (unmeasured). `aa_intelligence` has no default and a missing value raises ValueError.
- `need_tokens` must be a positive finite number (an int or integral float); bools, non-numeric values, NaN/inf, non-integral floats, and values <= 0 raise ValueError.
- Unknown risk and unknown role values raise ValueError. The role `"drive"` is accepted and uses alpha 1.1 and trajectory factor 1.3.
- For high and critical risk bands, a candidate below `I_min` fails closed. The only escape is `relax_floor=True` with a non-empty `relax_reason`; when applied, result keys `relaxed` and `relax_reason` are set. A blank reason is not accepted.
- For low and normal risk bands a floor miss does not raise: the highest-intelligence candidates are kept and ranked, and `relaxed` stays false.
- There is no hardcoded fallback model. If no candidate is eligible, both `resolve_review_plan` and `resolve_model_for_task` raise instead of returning a default.
- Catalog fallback (W27/D-2637): during a DB read failure, registered offline legs remain eligible; operator deactivation cannot be enforced while the DB is unreadable. A `catalog_db_error` alert is emitted once per failure episode and rows carry `catalog_source=offline_fallback_db_error`.
- Exclusions (family/author/gated/availability) are applied in every fallback path, including relaxed-floor paths.
- The context gate requires `ctx >= need_tokens * trajectory_factor`; role trajectory factors are applied consistently.
- Risk monotonicity uses `envelope_intelligence` as a best-effort envelope: candidates are filtered to intelligence at or above the best lower-band pick; when that leaves none, resolution falls back to the floor rules, so the envelope cannot be met in every case.
- Tie-breaking uses an epsilon band with absolute utility thresholds of 0.5 and 0.3 utility points.
- Stability is measured by tools/spawner_sensitivity.py over several seeds (key `stability_seeds` in docs/spawner-sensitivity.json); high/critical beta_excess 0.6 and critical gamma_cost 4.0 keep the intelligence +-1 pick flip rate <= 0.10 on every listed seed; the flips that remain at critical are the cost of the hard risk-monotone envelope (critical's intelligence floor is the best lower-band pick, a hard filter), and the strict monotone guarantee (1e-9) is kept.
- The committed sensitivity artifact is `docs/spawner-sensitivity.json`. Regenerate it with `python3 tools/spawner_sensitivity.py --out docs/spawner-sensitivity.json --catalogs 200`. Flip-rate numbers are read from that file; do not invent numbers — see the file.
- The `cost_per_task_usd` field is the catalogued price in USD per task. Utility subtracts `cost_per_task_usd * gamma_cost` in utility points.
- Absolute cost scale matters on purpose: a 10x price change may reorder near-ties inside the epsilon band because cost is real money. Outside the band the order follows utility at any cost scale (proved by `test_order_follows_utility_outside_epsilon_band_any_cost_scale`).
- Speed-scale invariance (`test_speed_scale_invariance`) holds because speed is only a relative tie-break inside the band.

---

The catalog query exposes sourced observations, effort, harness and staleness in `benchmark_rows`. See [verified benchmarks](spawner-benchmarks.md). [Snapshot recovery](spawner-leg-state.md#snapshot-read-errors-slice-1) covers bare model reads at launch.

Continue with [review protocol, interfaces, and operations](spawner-operations.md); see [OOM policy](../deploy/oom-policy.md) for repository checks versus live-pressure evidence.
Codex writers run the [host preflight](native-codex-writer.md#host-preflight) before opening a model turn. Native and routed launches use the same Rust approval-policy check.
The [watchdog](spawner-operations.md#watchdog) uses live log activity and edits when computing the stuck deadline.
Local Codex review cancellation [waits for checkout cleanup](native-codex-writer.md) after the process monitor confirms the stop.

Review login and sandbox initialization failures use the recorded reason from [refused dispatch](spawner-operations.md#refused-dispatch-d-3605-a). A clean checkout lets the dispatcher try the next eligible leg.
The [host executable resolver](lean-review-harness.md#harness-lookup) is shared by planning, discovery, probes and native launch preparation. Host bootstrap can supply installed tools even when the service starts with an empty PATH.
Repository review prompts state the build allowance for the seat. A verified test archive supplies the replay without rebuilding.
The served-model probe cache has a five-minute freshness bound,
not a five-minute completion or delivery SLA; see the operations guide for details.

Cross-host ps: see [site configuration and transport](spawner-ps.md); [host readiness](placement-rules.md#host-readiness-consumer-contract) requires a matching ps entry and string source paths. Its ps `target` and overflow `ssh` must be the same string, even for aliases of one machine; mismatch lines name both values. A malformed run inventory reports `runs: invalid_response` and leaves the live-run count unknown. Ordinary malformed host/probe and state-write errors emit per-host failure lines rather than aborting the fan-out; resource exhaustion (`MemoryError`, `RecursionError`) and process-control exceptions propagate instead.
# Remote ps protocol

The SSH ps endpoint serializes only running and queued records, including `run_kind` so the feeder can read the item keys in a fleet-session card. Terminal history
does not consume the 1 MiB transport budget. For durable transitions including terminal results, use `plangraph-spawn runs --changed-since CURSOR_JSON` with a separate cursor per host. On each legacy producer host, set `PLANGRAPH_LIFECYCLE_PUBLISHER` to the installed Rust `pg-spawnd` binary when activating the journal.
Malformed terminal fields do not hide live runs; malformed live or oversized replies name the queried host as unknown rather than silently omitting it.
Rust source-filter tests and pytest's real `configured_hosts` checks consume
`tests/fixtures/doctor_sources.json`, binding both validators and probe limits
to the same accepted/rejected cases. Rust embeds JSON, never Python source or
an interpreter; CRLF checkouts cannot break the doctor's deadline-limit checks.

OOM wrapper lines are recognized by their known event shape, including `wrapper:` prefixes and extra metadata. The known event is retained in `events`; extra metadata is redacted into an `oom_telemetry_detail` event. Unknown or diagnostic-bearing envelopes remain in stderr. These untrusted telemetry events confer no provider identity or authorization. OpenCode structured `type=error` messages survive display-text decoding and supply attempt diagnostics. When all legs fail, the run reason selects the last real attempt before accumulated errors or stderr. The three Dell incident captures are replayed by `tests/test_spawner_oom_reason.py` using `tests/fixtures/spawner_dell_oom.json`. Failure classification also uses the route harness for jobs without command metadata and filters progress from a stored final-attempt reason.

See [admission contracts](operations/spawner-admission-contracts.md) for split admission and cleanup details.

Quota polling considers only the newest request of a session, including a 429 without text. Timestamp-less pool observations keep their first-seen hold until recovery; database reads select the latest row per window. Gateway session tags retain the full per-launch UUID to avoid truncated-ID collisions across retries or parallel runs; see the [witness-share alert](spawner-reliability.md#witnessed-share-alerts).

Stale-base waivers require PLANGRAPH_BASE_DECISIONS_FILE configured by the operator. Admission fetches its origin/main, requires one decision row whose DECISION cell contains Source: operator, Waives: spawn-base:<checked-base-sha> and Origin: <fetched-origin-sha>, and refuses missing, duplicate, unreadable or mismatched proof. A card D-id alone never waives lag or failed fetches. Refused-worktree cleanup requires matching created_by_run_id and never removes continuations or admitted workers.

Run-worktree spawns validate the selected creation base before cutting a tree, then
validate its checkout and any review diff before launch. Caller HEAD does not
admit or reject a new worktree. Clean main is fast-forwarded when behind; a main
checkout already at origin/main needs no mutation and may retain local edits.
Session launch (`src/plangraph/spawner/sessions.py`), routing `bin/fleet-launch`,
and the external package-worktree script do not call this gate in this part.
When launching or relaunching a background session (`claude --bg`), `Sessions`
spawns `claude` directly via Python subprocess (never through the Bash tool),
so `tools/hooks/bash_guard.py` denies every non-resume `claude --bg` /
`--background` invocation in the Bash tool unconditionally under rule D-158
(only `Sessions` allocates session name counters; `--resume <uuid|hex>` without
`-n`/`--name` stays allowed).

The Rust fleet launcher's `--respawn` with positional `writer-NNNN` or `--session writer-NNNN` requires a saved record on the selected host for the exact writer name and worktree. Forwarded dry runs check that same destination record.
The launcher passes the saved ID and name to the harness and retains the ID when a successful resume returns none.

Cancellation waits for an in-flight worktree creation thread before returning;
new unlaunched attempts are removed, and normal Git branch deletion removes the
new lane only when it is unoccupied and merged into the fetched origin/main.
Continuation evidence remains protected from automatic removal.

Launch-admission refusals apply the same safe branch cleanup to owned new
attempts, so a named lane can retry after origin advances during creation.

Spawner startup checkout identity reads decode Git output explicitly as UTF-8 with replacement for invalid bytes, matching the other spawner subprocess reads.

Gemini Flash retirement (operator 2026-11-14): all versions and effort variants
are refused with `gemini_flash_retired` before dispatch, including card targets,
CLI overrides and MCP requests. The model list filters retired rows even from
older databases. D-5903 enables Hydrogen high for implement after Sol and medium for read-only tools review (agy plan mode).
Both inherit the agy Claude capability bounds and remain unwitnessed: AGY emits no served-model telemetry.
Historical records remain readable; the retired benchmark model row exists only
for benchmark foreign keys and never appears in the model list.
Native Codex writer and review worker placement: [run contract](native-codex-writer.md). Before checking a head, the native writer rebases it onto advancing main. A conflict keeps the original head and gives its owning review the base recorded at admission. An orchestration-only flag in either the host registry or placement policy excludes the host from build-capable review admission. Admission refuses missing cargo/git/codex with `tool_missing` and failed workspace-write startup with `sandbox_unavailable`; admission uses the shared harness PATH fallback before resolving tools, and the writer and final gates reuse the recorded effective PATH. Inline-only native reviews receive shared item context and the inline change. Tools-capable reviews also receive the original writer brief and repository instructions. See [host tools](host-tools.md) for the shared compiler cache and [disk admission](operations/spawner-disk-admission.md) for its host-configured cap. Native Codex review launches resolve `PLANGRAPH_CODEX_BIN`, the user install, then PATH. Missing clients return exit 10 with `REVIEW <tag> FAIL client_missing <path searched>`. A native writer turn that hits the Codex usage limit ends the run at once (exit 11, result `QUOTA`, status `QUOTA <reset>`): booked with `quota-result --harness codex`, committed head pushed. `overflow.native_spawn` (the launch boundary of MCP, CLI and a forwarded target) calls `pg-spawnd lane-admit` against the state of the host that runs the writer and refuses an item key a live writer run there holds (status not released by the shared ownership rule, `stopped`, `limited`, `needs_input`, `orphaned` and surviving processes included; the key is the typed `items[].key` of a versioned batch, the statement lines of a plain brief, or a card key, `PLANGRAPH_SPAWN_ITEM` included), naming the run, with reason `lane_collision`. A run record whose liveness cannot be decided (unreadable, not an object, missing or unknown status or role) refuses every keyed launch with reason `lane_unreadable`; more than 50 keys refuse as `lane_too_many_keys`. Only that verb sets `lane_admitted`, which makes the run's `item_keys` its whole membership. The verb first refuses a `push_ref`, effort or review override the supervisor would refuse. A queued launch has its options checked and its keys admitted before its `queued` record is saved (the record carries the admitted keys) and is checked again at launch; a target host's lane refusal keeps its reason and holder through forwarding and into the final refusal when no host accepts. Check only: concurrent dispatches and `resume` are not covered. A fix-round resume prompt accepts literal `\0` text and rejects a NUL byte before invoking the transport.

Implement and native writer cards with an explicit batch roster pass through `plangraph batch admit` before placement (see [writer feeder](writer-feeder.md#batch-roster-admission)).
Native agy CLI reviews (D-6054) use a disposable `git clone --shared` at the
stamped HEAD with origin removed. Commands are pre-approved inside that checkout
so headless plan mode can inspect callers and run bounded tests without a
permission prompt. This is checkout isolation, not a command security sandbox.
The original checkout remains the provenance source and is rechecked when the
review ends. The clone lives through completion and quota fallthrough setup,
then is removed. Empty or whitespace-only agy responses produce an explicit
`VERDICT: FAIL` with available tool frames and stderr diagnostics; they never
gain a served-model witness or count as a passing seat. No empty-output retry
can replace the required repository-access review.

Review hard walls default to 25 minutes and implement/fix to 90 minutes; progressing runs retain these prior budgets (`opencode-go-subq-savant` raises the stall/max watchdog thresholds to 60/90 minutes for long-context first tokens). Daily-cap and `HTTP 429` refusals book via the standard leg-state store and fall through to the next eligible leg. Read-only git status/diff/log and GitHub run/status polling do not count as tool loops. Queue expiry preserves records owned by live or unobservable supervisors.

Every emitted context pack includes this rule within its size cap: new code is Rust with Rust tests; no new Python or shell file; an allowlist line needs an operator D-id. The planner brief template carries the same rule (D-5912).

Review routes use rule 3.66(f10) for eligible ordinary heads and D-6652 for its protected and separate GPT-head paths. An unpinned native review starts the complete weak pair if its preferred smart reservation is full. If a smart run and its alternates return no verdict, the original run records the replacement group and its child run IDs in `seat_fallback`. The Python detached supervisor keeps its original task alive through fallback and writes both replacement run IDs to the original seat group. Waiting parents read the same finalized group receipt before reporting its effective seats. Implement keeps Codex first; Sonnet high (xhigh for a `hard` card) is routed only while Codex is limited, run record `route_reason: codex_limited`. CLI quota responses retain the harness and card account. Antigravity quota keys use agy:<model> without effort and each model resets independently, including for account-scoped quota reports. Route JSON exposes all three agy_quota_states with reset_at evidence and the last probe attempt. Rust Git fixtures isolate inherited hook redirects, keep repositories in temp directories, and guard source config plus fixture-owned registrations. Rust review kinds `agy-cli` and `claude-cli` select admitted review legs; Python MCP rejects these native kinds. Hydrogen and Argon use agy plan mode with preallowed read tools. Hydrogen reviews start with a private AGY home containing only account state, so global MCP configuration cannot delay startup. Writer aliases (codex, gpt/openai) share review.family.writer_key across route, spawn admission and seats; registered leg/model families take precedence. Unknown writers fail with accepted names. Python seats and native initial/quota-retry launches carry the resolved gateway family (gpt for OpenAI) in X-OmniRoute-Author-Model and X-OmniRoute-Exclude-Family; missing or placeholder writers refuse launch. The resolved writer families are excluded. Every run record carries `harness`, `harness_version`, `harness_fallback` and `host` (written at launch; `unknown` when unreadable), and `spawn harness-report [--hours 24]` lists runs, failures and no-verdict reviews per harness (details: routing.md, own harness first). MiMo Pro follows Hydrogen-high for exact GPT-head diffs with the [bounded repository review tools](operations/spawner-mimo-seats.md#mimo-pro-inline-reviews).
Sonnet uses Claude restricted review tools and high effort. The seat receives the bound diff and can use Read, Grep and Glob. Sandboxed Bash allows scoped pytest, crate-level Cargo tests and fast checks in the review checkout. A counted pass needs a standalone `TESTS:` report with the command and its summary. When the host sandbox is unavailable, the run records `sandbox_unavailable` and retains file tools. CLI reviews require a clean checkout and an exact HEAD fast-checks stamp. Rust binds the review verdict and findings to the checked head. Agy keeps the selected model as request metadata and reports the served model as unwitnessed when authenticated telemetry is unavailable. Claude must report a single Sonnet model for CLI-reported provenance. Repository HEAD and tracked cleanliness are rechecked at completion. Failed/quota streams never count. When tests share a Cargo target across worktrees, verify that `CARGO_BIN_EXE_pg-spawnd` belongs to the intended revision: a stale main executable can reject branch-only CLI kinds or misinterpret checkout diff_ref. A controlled main/branch comparison reproduced stale executable and unit-test inventory reuse. Use the inherited host shared Cargo target; private diagnostic targets are forbidden. See [disk admission and cleanup](operations/spawner-disk-admission.md) for leases and target limits. The Unix keeper integration uses production modules with stdlib setup; its direct Python inputs in `tools/ci_select.py` select Rust CI. The writer-family regression imports the checkout's table through the Rust test helper. Record/provenance assertions also run on Windows. Initial launch and quota fallthrough share Rust review preparation: select transport before interpreting diff_ref. CLI checkout refs avoid the inline SHA validator; inline-only legs retain strict validation. Each native CLI retry requires the same stamped HEAD. Keeper counts the final serving attempt after quota refusals, preserving cli_reported trust for Sonnet. Native CLI reviews use card.cwd or legacy diff_ref.repo, then the daemon checkout if neither is supplied. Symbolic diff heads resolve there and must equal its stamped HEAD.

Seat-pool cleanup tests create their initial commit with Git plumbing in an
isolated fixture environment, without signing, hooks, index updates or automatic
maintenance. Fixture Git failures retain stderr; Windows fixture subprocesses
use CREATE_NO_WINDOW. The cache-survival assertion also runs in a 50-iteration
stress test. Windows CI and recorded reruns provide platform evidence.

Native writer progress admission: [run contract](native-writer-progress-admission.md). Restart reclaims a pre-launch slot only with proven owner death, a matching queued record and evidence that no launch scope started. The Linux supervisor writes sampled `peak_rss_mb` and `cpu_seconds` to the terminal run record when measurements are available. Review seat admission per leg: [seat admission](checkpoints/LE-SEAT-BURST-DRAINS-SMART-REVIEW-LEG.md). Disk floor guards, allocated Cargo cap accounting and cleanup-before-refusal: [disk admission](operations/spawner-disk-admission.md).

[Per-item checkpoint and status notes](checkpoints/), e.g. [keeper-refused completion deliveries](checkpoints/LE-KEEPER-REFUSED-CALL-LOOPS.md). Add new notes there, one file per item, rather than appending here. A Codex writer of any role except review gets `--add-dir` for its cwd's git common directory and the cargo pool root (`spawner/git_guard.py::codex_writer_dirs`); the spawn is refused before launch when either is not writable. A native run supervisor holds the shared cargo lease only while it launches the writer. MiMo Pro reviews with OpenCode's read-only tools (read, glob, grep, list; shell only for plain `git diff/show/status/log/rev-parse`, `cargo test` and `pytest`, with deny rules for shell metacharacters, redirects and git output, exec and config options); implement and orchestrate stay inline-only. Tools that run cargo find it in `$CARGO_HOME/bin` or `~/.cargo/bin` when PATH lacks it. A Claude writer (implement or fix) runs with `--permission-mode acceptEdits`, Read, Grep, Glob, Edit, Write and Bash only for `git status/diff/log/show/rev-parse/add/commit`, pytest and `cargo test/check/fmt/clippy`; push, config, reset, rebase, checkout, switch, worktree and hook skips are denied, and it gets no MCP server (`routing_support/claude_seat.py::claude_access_args`). It keeps the run's git identity, so an exit 0 without a commit or tree change ends `writer_no_changes`. Research and orchestrate runs stay in plan mode.
