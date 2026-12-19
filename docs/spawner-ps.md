# Cross-host ps

`plangraph-spawn ps` and MCP `plangraph_agent_ps` read the same fleet view.
`--all-hosts` is an alias for the default. `--local` reads this host's stored
records and `--active` omits terminal local history. Without site configuration,
the listing can still report local records. An optional
`$XDG_CONFIG_HOME/plangraph/ps-hosts.json` (default: `~/.config/plangraph/ps-hosts.json`)
supplies `{"hosts": [{"name": "display-label", "target": "ssh-alias"}]}`.
Keep this file private and outside the repository. Names are public display
labels; targets and transport stderr never appear in replies.
The installed view uses the bounded `runs --changed-since` transport. Each
owner needs `pg-spawnd` available to its SSH shell.

The local listing skips unreadable records. Native batch admission requires a
readable ownership inventory and refuses if a run record or its relevant
private launch request is malformed.

The explicit Python compatibility collector needs `python3` and plangraph
available to the SSH shell on each POSIX host.
Windows entries use `win_src`, for example `C:/source space/plangraph/src`;
the command normalizes path separators for cmd.exe, groups the source guard
so an existing directory reaches Python, and runs
`python -m plangraph.spawner.remote_ps` with that PYTHONPATH.
A host's checkout path and optional `state_dir` come from the host registry when it has one
(`hosts.json`, matched by id, alias or SSH target); the query runs with `PLANGRAPH_SPAWN_STATE` set to
`state_dir`, so runs launched into a nondefault state directory are listed.
Queries run concurrently with a three-second subprocess timeout (nine seconds for a WSL or Windows host) and no interactive
authentication or retries. The remote endpoint reads only local records, preventing
recursive fan-out. Only live remote records are included, labeled with the
configured host name. Failures yield a named `unknown` row with the fixed reason
`host query failed`, `host src missing` (exit 44), or `host unreachable` (exit 255).
Transport failures additionally expose a bounded `error` field containing only a
recognized exception class and SSH exit code, such as `HostQueryError (SSH exit 1)`.
Exception messages and stderr remain private, including missing-module diagnostics;
stderr size cannot invalidate a successful response. MCP preserves the structured
error and never truncates unknown rows as ended-run history.
Doctor checks each entry with `src` or `win_src` in parallel, reporting `ok`,
`src missing`, or `unreachable`, with a three-second timeout per host.
An empty XDG setting uses the default config location. Invalid entries produce
an `invalid-config` unknown row without suppressing valid entries. An unreadable,
malformed, or incorrectly shaped configuration file produces one `invalid-config`
unknown row with reason `host query failed`, preserving the local listing without
exposing configuration contents. A missing file or an empty hosts list remains
local-only. Fan-out uses at most 16 workers; stdout is capped at 1 MiB and stderr
is discarded. MCP performs the fan-out off the event loop. Only unknown rows
expose reasons.

The shared roster merger gives the owning host's observation priority when
several rows carry the same run ID. The mirror can supply missing batch
metadata. Process and host measurements come from the owning observation.

## Owner projection

The dispatcher stores the latest owner metadata and the last contiguous cursor
for each host in `run-lifecycle/owner-projection.json`. A successful read can
advance this cursor only with a complete page. A failed or discontinuous page
keeps its last bookmark, and a later read tries again. Remote origin receipts
remain visible as `unknown` with `owner_freshness: quarantined` until the owner
answers for the run. A verified terminal owner row removes the active entry.
The installed `ps` command overlays the owner's live fields on the dispatcher's
receipt and emits one row per run ID. The receipt keeps the assigned item keys.
The same refresh supplies installed `wait`, `status` and metadata `result`, as
well as MCP status and bounded spawn waits. Concurrent readers retry the short
publication lock within the query budget. A live observation from the same
generation leaves a settled dispatcher receipt intact. For legacy receipts,
an owner start after the recorded end can establish a resumed round. A
dispatcher cancellation remains visible during an owner outage. Wait and
active PS recognize ended runs with legacy terminal status names.

On Linux, `plangraph_agent_ps` and `pg-spawnd record-recover` reconcile local
running records when recorded process identities prove the child and supervisor
have gone. They publish `stalled` with reason `dead_pid` through the lifecycle
journal. Before reconciliation, MCP status reports `exited` with reason
`pid_gone` for the same local record. Local admission uses this evidence to
count available writer places. Remote owners, confinement scopes, and recorded
survivors keep their own reconciliation authority.

### B16 bundle replay

Replay an extracted bundle with the daemon from the release under test.

```sh
PLANGRAPH_B16_BUNDLE=./bundle pg-spawnd replay-b16 b16.tsv
```

The command joins `owner/runs/<run-id>/record.json` and
`dispatcher/<run-id>/record.json` by run ID. The bundle's `runs.tsv` is an
inventory. The paired record files determine which runs are replayed.
Replay publishes the captured owner records into a temporary journal, then
applies its pages to the captured dispatcher receipts with the dispatcher
projection. It uses no live state or network transport.

The report has one row per pair in run ID order, with `run_id`, `owner_state`
and `dispatcher_state` columns. The command prints the terminal and still
running counts. An unset or empty `PLANGRAPH_B16_BUNDLE` skips the replay
without writing the report.
