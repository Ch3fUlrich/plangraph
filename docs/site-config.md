# Site configuration

The repository is public and holds no site values: host names, user paths, keeper URLs,
token file paths, private project names. Those live in **one site configuration file**
outside the repository, read by product commands. It is data, never code: a host that
needs behaviour gets a `plangraph` subcommand, not a script.

- Path: `$PLANGRAPH_SITE_CONFIG`, else `~/.config/plangraph/site.toml`.
- Copy [the example](../examples/site.toml.example) to that path before setting up a host.
- Loader: `rust/plangraph-cli/src/site/config.rs` (`SiteConfig::load`). Unknown keys are
  refused with the key name only; values never appear in messages or logs.
- A missing file means the defaults shown below; a command that needs an unset key
  (for example `keeper.url`) names the key and exits 2.
- `~/` in a local path expands to the home directory. `$HOME` in a `host_run` value
  expands on the remote host.
- Secrets never go in the file: a keeper principal names its `token_file` (mode 0600,
  checked before use; the token itself is read only by the keeper client).

Host facts (SSH route, WSL distribution, checkout roots per repo) stay in the host
registry `hosts.json` (`pg_worker_core::hosts`); the site config points at it with
`paths.hosts` and selects a host by registry id or alias.

Native writer lab admission uses the destination host's lab profile on launch
and resume. A card that sets `lab_required` needs an enabled profile there.
The held-out gate must live outside the writer's readable roots. A private lab
writer uses the registered non-training review route.
The lab writer's writable roots must exclude the supervisor's interpreter
admission directory. The lab writer and its preflight write probe use the
same run-local temporary directory.

## Schema

```toml
[paths]
checkout = "~/code/plangraph"                         # product checkout on this host
hosts = "~/.config/plangraph/hosts.json"              # host registry
keeper_snapshot = "~/.local/share/plangraph/plan.snapshot.json"

[host_run]                                            # plangraph host-run
host = "build-host"                                   # registry id or alias; --host overrides
repo = "plangraph"                                    # registry repo id = remote main checkout
base = "origin/main"                                  # HEAD on it travels without a bundle
jobs = 16                                             # ceiling for the automatic Cargo job budget on the host
target_dir = "$HOME/.cache/plangraph/cargo-target"
work_dir = "$HOME/.cache/plangraph"                   # disposable worktree host-run-<name>
path_prepend = ["$HOME/.cargo/bin"]
tail_lines = 45                                       # lines kept per command

[keeper]                                              # plangraph keeper --as ROLE
url = "http://keeper.example.invalid:8000"
python = "python3"
timeout_s = 60

[keeper.profiles.plan-order]
token_file = "~/.config/plangraph/plan-order.token"

[keeper.profiles.attended-impl]
token_file = "~/.config/plangraph/attended-impl.token"
timeout_s = 120                                       # optional; url is optional too

[resume]                                              # plangraph resume-digest --role
stale_minutes = 30

[resume.projects]                                     # role -> project of its ready list
plan-order = "plangraph"

[resume.role_aliases]                                 # session names outside <role>-NNNN
router-00 = "routing"

[site_check]                                          # plangraph doctor site
dirs = [
  { path = "~/.local/bin" },
  { path = "~/.local/libexec" },
  { path = "~/.local/share/plangraph/handoffs", depth = 3 },
]
allow = ["uv", "uvx", "gitleaks", "shellcheck", "protoc"]   # third-party tools by file name
```

## Commands that read it

| Command | Keys | Replaces |
|---|---|---|
| `plangraph host-run [--host ID] CHECKOUT CMD...` | `paths.hosts`, `host_run.*` | per-session `ws-test.sh` kits |
| `plangraph host-profile (check\|env\|drift) PROFILE` | `paths.checkout` | hand env lines in unit files and per-host drive notes |
| `plangraph keeper --as ROLE ARGS...` | `paths.checkout`, `keeper.*` | one `pgk-<role>.sh` wrapper per principal |
| `plangraph resume-digest --role ROLE [--card F] [--tree D]... [--since T] [--job D]` | `paths.keeper_snapshot`, `resume.*` | Keeper, Git and open oversight findings |
| `plangraph doctor site [--limit N]` | `paths.checkout`, `site_check.*` | nothing: the gate that keeps site directories script-free |

Each invocation owns a distinct remote worktree, bundle and temporary Git ref.
Use `--run-key KEY` to label the worktree. Use `--full-output` to retain the complete command output, including
fast-check diagnostics and receipt export.
Inside a Codex workspace-write sandbox, `host-run` exits before SSH. Use the orchestrator or a worker-placed run.

`host-run` ships HEAD as a git bundle of `base..HEAD` when HEAD is not on `base`, checks
it out in a disposable worktree beside the host's main checkout, runs each command from
the worktree root, prints its last `tail_lines` lines and `== rc=N`, removes the worktree
and exits 1 when any command failed. The executing host needs a version of
`plangraph` that supports the host-run build step. Each step uses the shared
Cargo pool budget with `host_run.jobs` as its ceiling and a floor of two.
Caller-provided `CARGO_BUILD_JOBS` and `RUST_TEST_THREADS` take precedence.
The disposable worktree uses the suite build settings. Cargo disables
incremental compilation and uses the host sccache service when configured.
Host-run commands on Unix are non-interactive. If the client disconnects, the
remote build step stops its process group and releases the Cargo lease. The
remote shell cleans up the disposable worktree and any uploaded bundle.
When the product checkout holds `configuration/hosts/<host>.toml`
the host's profile applies: the checkout is the profile's `[checkouts]` entry for the repository the
local checkout's `origin` names (a head of another repository no longer runs in the default clone),
the profile's `python_env/bin` leads `PATH`, and the cargo target and work directory sit on the
build and worktree drive the profile's selection rule picks from the free space measured on the host
(`most-free`, `round-robin` rotates across runs, `ordered`, `pinned`); no drive with room is a
refusal. `host-profile check` validates a profile (a file or a host id), `env` prints the unit
environment file with `$HOME` substituted, and `drift` lists drives that are missing or below
`min_free_gb` (exit 1).
On Linux, `env` and `drift` verify that build, worktree, and WSL drives are mounted before
using their free-space readings. An unmounted drive appears as missing.
Host-run reserves a round-robin cursor under the shared drive cursor lock and reports
a read or write failure before launching work.

`host-run` advances the persisted cursor for a role when its selection rule is
`round-robin`. For native writer launches and resumes, the receiving host uses
its registry `self` entry to locate the product checkout and read the build
drives in `configuration/hosts/<id>.toml`. When the profile supplies no build
drives, admission uses `PLANGRAPH_BUILD_MOUNTS` from the host registry or the
launch environment. The Cargo target is `<mount>/plangraph/cargo-target`.
Native writer admission refuses the home-cache fallback. A missing build mount
setting produces a `disk_low` refusal that names the receiving host.

`keeper --as` runs the keeper client of `paths.checkout` in that checkout with `PG_URL`,
`PG_TOKEN_FILE` and `PYTHONPATH` from the profile; a relative `--file` argument is made
absolute from the caller's directory first. Exit 124 on timeout.
For `define --check`, the role profile supplies the same URL, token file and
timeout to the native preview command. The preview resolves definition files
against the caller's directory, and it supports JSON output and unambiguous
option abbreviations even when the configured checkout predates previews.

`resume-digest --role` prints the snapshot age (`STALE` past `stale_minutes`), items the
role holds with lease state (`EXPIRED`), `LAPSED` claims the card lists that the keeper
does not, the project's ready list, open operator tasks for `routing`, and per tree the
branch, ahead/behind `--base`, dirty count and commits since `--since`. `--job` adds the
watcher outcomes of `plangraph resume-digest JOB`.

`doctor site` walks every `site_check.dirs` entry to its depth, skips directories that hold
a `.git` entry (checkout copies), and reports each executable or script that is not
installed from the repository: `UNMANAGED <kind> <path>` with kind `script`, `binary`,
`link` (a symlink leaving the product checkout), `backup` or `modified` (a receipted release
binary whose bytes changed). Installed means named with its digest in a release receipt
(schema 1 or schema 2) written by `plangraph host-sync --install-release`, or a symlink into
`paths.checkout`. The last line is `site-check: unmanaged=N (...) installed=M allowed=K dirs=D missing_dirs=E`;
exit 1 when N > 0. `host-sync --install-release` prints the same line after an install.
A legacy receipt can omit its schema. An explicit schema must be the integer `1` or `2`.
A receipt with an invalid schema contributes no binary digest evidence.
Remote drive probes apply the host-run quoting rules before invoking the host shell.

Every run of these commands (and of `plangraph landing verify-hosts` and the
`plangraph land-train` rollout steps) appends one JSON line (command, outcome, counts; no
values or arguments) to `<state>/site-commands.jsonl`. `landing verify-hosts` and
`land-train deploy-train` also fall back to `paths.hosts` from this configuration when
`PG_LANDING_HOSTS` / `PG_LAND_DEPLOY_HOSTS` are unset.

Use `plangraph host-run --host ID CHECKOUT CMD...` for a committed checkout,
`plangraph review --repo DIR --head SHA --exclude-family FAMILY` for a review,
and `plangraph land-train check --repo DIR --base REV --head REV` for the
base-pinned read-only train check. Repeat `--exclude-family` to add reviewer
exclusions to those inferred from writer trailers. The installed host-sync unit calls
`plangraph host-sync run`. These commands record their exits in
`site-commands.jsonl` and queue a `site-command-failed` alert for routing on a
nonzero exit. The alert contains the command name, host, exit code, and head
when available. Rollout steps use `train-deploy-failed` alerts.

The inventory of the site scripts these commands retire is
[site-scripts-inventory.md](site-scripts-inventory.md).

The role-based resume digest includes the open oversight inbox addressed to
the overseer. An unreadable inbox appears as a blind section.

## Lab profile

The `[lab]` table configures the Rust spawner and its native writer on each
participating host. Enable the profile with `enabled = true`. The router treats
repositories as private unless their canonical checkout paths occur in
`public_repos`. Private routes require an explicit non-training catalog entry.

`deny_paths` lists repository-relative file paths and directory prefixes.
Prompt admission checks explicit file paths and the changed paths of registered
diffs before reading their contents. Keep research datasets outside the writer
checkout and its Git history.
Checkout admission refuses malformed lab settings before invoking the adapter.

Lab writer hosts need Linux Landlock, a systemd user manager, `jail_bin` pointing
to the worker's absolute `pg-jail` executable, and `heldout_gate` pointing to
a trusted absolute executable outside the checkout. The gate runs in a separate
jail against the checked head. `writer_home` identifies a dedicated Codex
directory with the approved provider's credentials and settings. Configure the
same profile on the dispatch and target hosts. The target refuses a lab request
when its local profile is disabled.
Lab turns receive the writer's Cargo settings, admitted item keys and scrub-word
path through the jail's environment. They also receive `PLANGRAPH_OUTPUT_DIR`
with write access to that directory.
The jail also passes `PG_WRITER_LANGUAGE_BASE`, the pinned comparison base for
the commit hook, and `PG_WRITER_LANGUAGE_REFUSAL`, the path to
`lab-tmp/language-refusal.json` under the run directory. The file lives in the
jail's writable scratch directory so the hook can report a Python freeze
refusal to the supervisor.
The supervisor requires real directories when preparing lab scratch and home
paths for each turn.
