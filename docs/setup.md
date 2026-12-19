# Rust user setup

Build with `cd rust && cargo build -p plangraph-cli`, then put the resulting
`plangraph` binary on your PATH. This core provides `--version`, `env check`,
`setup apply [--dry-run]`, and `setup check`. Other commands are refused.
Setup performs no live service activation.

`setup apply --dry-run` previews the embedded `setup/manifest.toml`.
`setup apply` installs missing environment defaults; `setup check` reports drift.
Activate a Python virtual environment and run
`plangraph setup apply --component ci-dependencies` to install the same hashed
wheel lock that CI uses. `setup check --component ci-dependencies` checks the
environment offline. Adding `--dry-run` to apply previews the install.

Python seats and local preflight checks get Cargo settings from a current
`plangraph rust-build env`, using `USERPROFILE` when `HOME` is unset. During
GitHub Actions toolchain setup, the setup action supplies the CI incremental
setting before that binary is available.

The selected user home is HOME, with USERPROFILE as a fallback. The env-file path
is PLANGRAPH_ENV_FILE or `<home>/.config/plangraph/plangraph.env`.
Environment loading uses process values, then env-file values, then built-in
PG_URL, PG_LEASE_S and PG_HEARTBEAT_S defaults. Unknown keys are preserved.
Loaded values are returned as data and are never exported into the process environment.
These user-selected paths are configuration conveniences, not trusted security
inputs: a future admission gate must independently establish trusted identity,
config and state paths and check ownership/privacy before using them.

The env file accepts uppercase keys, optional matching quotes, comments on their
own lines and literal values (no expansion). Duplicate keys, invalid syntax and
inline keys containing TOKEN, SECRET, PASSWORD or API_KEY are refused, as are
underscore-separated KEY or PAT name parts. Ordinary PATH/COMPAT names are allowed.
Credential file paths ending in `_FILE` are permitted. Process credentials are
not subject to the env-file prohibition. No env values appear in diagnostics.
Setup preserves existing env values and comments and adds only missing defaults.

The setup contract supports `env` and `text` entries with home-relative targets;
JSON/hook merging is deferred. Unknown fields/formats, invalid env content,
unsafe paths, symlinks at or below home and non-file targets are refused. Optional `platforms`
limits an entry to the named Rust operating systems. Each target produces an
action line. Exit codes: 0 success, 1 check drift, 2 usage/refusal, 3 partial failure.

Changed targets use a same-directory persistent lock, a synced private backup
(last three kept), and a synced temporary file atomically renamed over the target.
Unchanged apply creates no backup. Check and dry-run create no directories or locks.
Unix files use 0600 permissions; reused Unix locks require the current effective
owner and one link, refuse symlink swaps, and are restricted to 0600. Held locks
refuse a competing apply. Windows uses the user's directory ACL for privacy;
lock handles refuse reparse following and deletion. Setup assumes the selected
home and its directories are controlled by the user, without concurrent hostile
ancestor replacement.

Run `cargo test -p plangraph-cli` and
`cargo clippy -p plangraph-cli --all-targets -- -D warnings` from `rust/`.
Linux and Windows CI run the portable setup contract. The suite drives setup and
environment checks through the installed binary's entry point in a temporary home.
Unix also checks filesystem permissions and symlink refusal.

## Temporal pilot preparation

Build the Linux command with `cargo build --locked -p pg-worker-core --bin pg-pilot-preflight`
from `rust/` and put the binary on the pilot host's PATH. The
[pilot runbook](plan/rtp1-live-run.md#pilot-step-a) lists the required settings and commands.

Setup reports `REFUSE setup-repo publishing the allowlist requires hard links` when the filesystem cannot publish the allowlist.
The destination parent must also support nonblocking directory locks.
Preflight validates both `PG_DEPLOYMENT` and `PG_BUILD_ID` with the worker's
Temporal identity rules.

## Keeper oversight timer

On Linux, `plangraph setup apply --component plangraph-oversight-check` installs
the Keeper service, its timer, and the host oversight service it depends on.
Setup enables the Keeper timer and starts its service to verify the installed
release. Every half hour the Keeper service starts
`pg-oversight.service` and waits for it to finish. The Keeper check then runs
from the main checkout with `~/.local/share/plangraph/keeper.json` and publishes
the digest in `~/.local/share/plangraph/oversight`. Host deployment installs
the independent `pg-oversight.timer`, which runs the due checks every minute.

The `pg define --check` compatibility entry uses the absolute native binary
from `PLANGRAPH_KEEPER_PARSER` or the local installation, with a 30-second deadline.
The local installation supervises the preview. Set `PLANGRAPH_BIN` to the absolute
path to the supervising CLI when it is installed elsewhere. A parser launch failure
or expired deadline returns a single diagnostic and exit 2.
