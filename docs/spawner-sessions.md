# Claude Code sessions

Five MCP tools drive real Claude Code sessions: `plangraph_session_launch`, `plangraph_session_stop`,
`plangraph_session_relaunch`, `plangraph_session_mark_ready`, `plangraph_session_list`. Subprocesses
are argv lists, never shell strings.

Everything invalid is refused with `ParameterRefused` before anything runs: name outside
`[A-Za-z0-9][A-Za-z0-9._-]{0,63}` or ending in `.ready`, cwd outside `cwd_roots`, model/effort/permission_mode missing from the
config lists, unlisted `mcp_config`, anything but exactly one of `prompt`/`prompt_file`, a blank
prompt or one starting with `-`, prompt/handoff outside `cwd_roots`, non-boolean `dry_run`, a name
that is a Windows device name (con, prn, aux, nul, com1-9, lpt1-9) or that differs only in case from
an existing session, `stop` of an unknown session, or `relaunch` with neither a ready marker nor a
`handoff`.

An old id is checked against `claude agents --json` before `launch` replaces a stopped record or a
relaunch proceeds: a poll that fails or returns garbage refuses the action (fail closed), and a
listed id outside `finished`/`stopped` refuses `launch` with "use relaunch" - in `dry_run` too, as
it only reads. Once the process has started, a record write failure still reports the started id.
A failure result carries a scrubbed `error` and the started `session_id` when known.

The config file is selected by `$PLANGRAPH_SESSIONS_CONFIG`, defaulting to
`~/.config/plangraph/sessions.json` when that env var is unset: `cwd_roots`, `models`, `efforts`,
`permission_modes`, `mcp_configs`, `style_text`, `compact_window`, `ctx_cap_tokens`, `session_names`. It fails
closed - an unknown key (including the removed `style_file`, `file_roots` and `windows_launcher`),
bad scalar or missing file refuses every action except `stop`: every action but `stop` loads and
checks the config, and `stop` alone runs without it. There is no default model. A present key must
carry its type and may not be `null`: `style_text` a non-empty string, `compact_window` a digit
string, `ctx_cap_tokens` a positive int. When unset, `ctx_cap_tokens` defaults to 300000 and
`compact_window` to `400000`. Launch env does not reach a background session when the daemon is already running, so user settings env holds the real value.
`session_names` is `role-counter` (default) or `free`: in
`role-counter` mode `launch` takes the role as `name` and starts `<role>-NNNN` (the next number of the host's one flock'd
`session-seq` counter, the file fleet-launch also draws from, for every role; never reused; an explicit
`<role>-NNNN` that is not the next host number is refused; the retired per-role `_counters.json` raises
the floor once and is removed); `relaunch` stops the old session (its record stays stopped), starts a new one under the next
number (`previous_name` = old) and is refused ("superseded") while a later record of the role is live.
`free` keeps free names and in-place relaunch.

`list` rows carry `parent` for a session launched with `parent=<role>`, `children` (the live
sessions whose parent is the row's role; only on a live row, so a handoff successor inherits them
under its new number) and `orphaned: true` for a live child whose parent role has no live session
(LE-CHILD-SESSIONS-LOST-AT-PARENT-HANDOFF). Work that outlives a turn is launched as such a child
or as a spawner run, never as an in-session subagent.

**Threat model.** The caller is the authenticated MCP principal. Other processes of the same OS
account are trusted - they can already run `claude` themselves - so same-account file swaps are out
of scope. The config is the trust anchor: on POSIX it must be a regular file (not a symlink) owned
by the current user with mode 0600 or stricter (no group/other bits), opened once with `O_NOFOLLOW`
and read from that fd. Windows applies no POSIX checks. The per-name locks serialise actions inside
ONE spawner MCP process (module-level `threading.Lock`s, no cross-process exclusion); one spawner
process per host is assumed - two spawner processes on one host would not be serialised against
each other.

The config read is fail-closed on POSIX: a platform without `O_NOFOLLOW` refuses the config
outright, `os.open` with `O_NOFOLLOW` refuses symlinks and any open failure ("not a readable
regular non-symlink file"), and the fstat of that one descriptor must show a regular file owned by
the current user with mode 0600 or stricter. The bytes obeyed are read from that same fd, never
re-opened by name after the checks (a swapped path cannot substitute content). `prompt_file` and
`handoff` must resolve inside `cwd_roots` and be readable regular files. An `mcp_config` must match
one of the `mcp_configs` entries by exact resolved path and still be a regular file when the action
runs; entries get no further per-file checks.

State lives under `<spawner state>/sessions/`: a `<name>.json` record per session, `<name>.prompt.txt`
(0600), the `<name>.ready.json` marker (handoff, card), and `audit.log` - one scrubbed JSON line per
action with the argv (prompt length only); a dry run writes nothing and leaves no audit line. The
prompt file is stored byte-exact for relaunch; the env redactor applies to audit lines, records and
results. The record carries a `state`: `launching` (with the
redacted argv and `launched_ms`) is written before the process starts, ending `running` on a resolved
id, `stopped` on a non-zero exit, `unknown` after a timeout, OSError or unresolved id - `session_id` null, `stopped_ts` unset, so `plangraph_session_list` shows the possible orphan and
`plangraph_session_relaunch` can replace it. A successful launch removes a stale
`<name>.ready.json`. Every audit write is guarded: when `audit.log` cannot be written the action's
own outcome stands. A successful or failed result dict carries the failure in a `warning` field; a
refusal or timeout keeps its own error and the audit failure is attached to the raised exception
only (as a `warning` attribute, not shown to MCP callers). `list` is audited like every action -
one audit line per call - and `audit.log` is not rotated by the spawner: rotate it with the host's
log rotation when a poller (e.g. ctx-watchdog) calls `list` often. `stop` on a stopped
record re-checks `claude agents --json` and stops a still-live id. The stop rule: the strict
`claude agents` poll runs first, and an id is sent `claude stop <id>` once unless the poll lists it
`finished` - a listed finished id is marked stopped without any `claude stop`, while an unlisted id
is still stopped, absence being no proof it ended. The stop is confirmed by a second strict poll;
a failed `claude stop` counts as already ended only when the id was unlisted before and stays
unlisted, every other failure refuses. A null-id record's id is resolved by name - the newest
non-finished `background` row started within 5 s of launch, ignoring finished rows - and when no
row falls in that window the record is marked stopped without a `claude stop`: residual risk, a
record without an id whose session has not registered in `claude agents` within 5 s of launch is
marked stopped by `stop` or `relaunch` even though the session may still be starting.
`claude agents --json` and `claude stop` run in the spawner server's own cwd (the session's `cwd`
applies only to the launch); the launch smoke checks that `claude agents` lists sessions started in
other cwds.
On Linux, stop snapshots local processes with the resolved full Claude session ID
and their descendants before calling Claude. After confirmation it signals surviving
members through PID file descriptors and checks for late session tools. It uses
libc when the Python runtime lacks the PID file descriptor bindings. A cleanup
failure leaves the record retryable. An orphan that lost its session ID before the
snapshot has no ownership evidence and remains eligible for stale-shell reporting.
Concurrent actions on one name are serialised by a per-name lock covering `launch`, `relaunch`,
`stop` (an id-only stop locks the name its record file carries) and `mark_ready`; names that differ
only in case share one lock.

`plangraph_session_mark_ready` writes the marker. Relaunch uses the `handoff` argument, else the
marker's handoff; with neither, the relaunch is refused. The freshness check (handoff mtime strictly
newer than the last successful launch, `launched_ts` - stamped only by a launch that resolved an
id) and path containment always apply, and the
record's old handoff is never reused.
The stored launch spec is re-validated before the old session is stopped.
The restart prompt takes its handoff and card from the launcher selection.
A different path in old prompt text produces a warning and leaves that pair intact.
The previous session id is excluded when resolving the new one (UUID in launcher
stdout, else a short id on a `background` row of the same name, else the newest `background` row by
name + startedAt near launch), and a post-stop launch failure keeps the record and marker for a
retry. When the record is already marked
stopped but still carries a session id, the id is looked up in `claude agents --json` first: a listed
row in any state but a finished/stopped one is `claude stop`ped before the relaunch - a failed stop
refuses the relaunch and launches nothing - while an unlisted id (or one already finished/stopped)
proceeds without a stop.

`plangraph_session_list` reports `context_tokens` (latest assistant usage sum - input + cache read +
cache creation - from the transcript under `~/.claude/projects/`, reading only the file's last
256 KB) and `context_pct`, a fraction in 0..1 of the configured `ctx_cap_tokens`.

On Windows every `claude` invocation - the launch, `claude stop` and the `claude agents` poll -
must run the real `claude.exe` found via `which`; `.cmd`/`.bat` shims are
refused because cmd.exe would parse the prompt. Sessions start `claude --bg` via
Python subprocess (never through the Bash tool), while `tools/hooks/bash_guard.py`
denies non-resume `claude --bg` / `--background` invocations in Bash
unconditionally under rule D-158 (requiring a UUID or hex id for `--resume`/`-r`
and no `-n`/`--name`, while keeping `claude -p`/`--print`, `claude --resume`,
`claude agents` and `claude stop` allowed).

## Fleet daemon ownership

On Linux and WSL, `pg-spawnd session` starts the background launcher in a user
scope under `app.slice` so a shared daemon started by that launcher survives
the end of an individual writer or reviewer scope. Without a working user
systemd manager, the launcher starts a separate POSIX session. Fleet session
control addresses the session ID, and stdio MCP helpers have their own
per-session process groups.

Fleet SSH command capture uses file-backed output so a peer holding an
output descriptor cannot extend the command's wait.

The Rust cancellation bridge prints a boolean stating whether the review
cleanup task owns completion. The overflow bridge takes a JSON string or
`null` on stdin and prints the transferred ref or the pinned checkout head.

## Watchdog writer identity

`pg-spawnd session watchdog-writer-spec WRITER_NAME SESSION_ID CWD` reads the
record in `launch/sessions/WRITER_NAME.json` for an observed numbered writer.
The JSON response returns the matching `spec` or `null` if the file is missing,
unreadable, or its session identity or working directory differs. For either
result the response sets `allow_younger_replacement` to `false` because
numbered writer sessions run in parallel. The watchdog and status wrappers
can use this lookup for writer rows.

## Stalled required sessions

The context watchdog calls `pg-spawnd session-lifecycle watch-stalled` on each
beat. A required local session with a live process, a pending tool call and
no transcript record for 30 minutes raises a `STALLED` alert through the
session-lifecycle inbox and owner notification path. The alert names the tool.
The same transcript position alerts once.
An unreadable transcript leaves other required roles eligible for stall checks.
Boot recovery checks the deliberate stop marker again after taking the role lock.

The numbered-session resume checks the command's permission mode, model,
effort, MCP config, settings path and context caps against its launch record.
Older records may lack some fields. The resume still requires the launcher
flags and checks every available recorded setting.
Each checked setting must appear once. Interactive roster entries require a live
process identity before they can block a replacement session.
If a background launch acknowledges a short job ID and session resolution fails,
the launcher records that ID and asks Claude to stop the job.

Worker session placement measures CPU load and pressure along with memory and
available disk. It prefers a host under its `cpu_load_threshold` when there is
one, with configured host order breaking CPU ties within a placement tier.
The checkout disk floor is `disk_floor_gb`, in whole GiB, and defaults to 5 GiB.
An explicit host below the floor returns a disk-specific refusal.

Plain writer briefs include `TEST_AND_BUILD_HOST` when the fleet session
command starts or resumes a writer. The label comes from the execution host.

## uv in WSL Windows checkouts

For working directories under `/mnt/<drive>/`, the Rust fleet launcher, local
seats and native writers set `UV_PROJECT_ENVIRONMENT` to a directory under
`$HOME/.cache/uv-envs/`. The launcher computes the SHA-256 key from the full
resolved checkout path. Moving a checkout to another drive or directory gives
it a different cache directory. The native supervisor prepares the cache path
under the host home and refuses linked components before granting writes to it.

Use `pg-spawnd uv-guard sync` or `pg-spawnd uv-guard run ...` to check the
project environment before invoking uv. For a Windows checkout,
`uv_windows_project_environment` means the environment is missing or could
write into the Windows checkout. `uv_windows_venv_home` means the existing
`.venv/pyvenv.cfg` could not establish a Windows interpreter home.
The guard checks uv's working directory and project overrides, including
`-C`, as well as explicit virtual environment and pip installation targets.
Pip can still select an interpreter by name or version. The guard refuses
targets whose parent-directory traversal it cannot resolve.

## Remote writer checkout identity

An explicit writer checkout starts on its pinned commit. The overflow caller
uses a transferred worker ref when one exists. If a registered worker already
has the commit and no bundle is needed, the Rust placement command supplies
a dedicated worker ref. The worker must resolve that ref to the pinned commit
before it starts the session.

The overflow caller passes the pinned commit and optional transferred ref to
`plangraph overflow-placed-base` before launching the worker. It uses
`PLANGRAPH_BIN` when configured and resolves `plangraph` on PATH otherwise.

Host bootstrap checks cover both Linux systemd scheduling and Windows task
registration. The Windows watchdog bridge uses the CLI selected by bootstrap,
even when that executable is outside PATH. The native installer writes the task
XML and reports Task Scheduler diagnostics when registration fails.
