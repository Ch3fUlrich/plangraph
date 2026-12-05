# DATA-NO-CODE-S2-FLEET-TOOLS

Site scripts move into the product. One site configuration file
(`~/.config/plangraph/site.toml`, `docs/site-config.md`) holds the host values;
`rust/plangraph-cli/src/site/` reads it for four new commands:
`plangraph host-run` (run commands on a registry host from a checkout's HEAD; replaces
the per-session `ws-test.sh` kits), `plangraph keeper --as ROLE` (one config profile per
keeper principal instead of a `pgk-<role>.sh` wrapper each; relative `--file` arguments
resolve from the caller's directory), `plangraph resume-digest --role` (the Keeper and Git
checks of the router resume-digest, with Rust parity tests) and `plangraph doctor site`
(fails on executables in the site directories that were not installed from the repository;
`host-sync --install-release` prints its summary line). `docs/site-scripts-inventory.md`
classifies 2425 site scripts: 2379 DELETE, 41 PORT, 5 CONFIG.

Open: the remaining resume-digest sections, the other fleet tools in the data repository,
`rollout.sh` (landing work), and folding `ps-hosts.json`, `overflow-hosts.json` and the env
files into `site.toml`. No site script is deleted by this change.
