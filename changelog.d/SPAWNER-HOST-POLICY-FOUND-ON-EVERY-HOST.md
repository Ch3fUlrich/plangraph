`pg-spawnd` now reads the fleet launch policy from the per-host copy the
installer writes at `${XDG_CONFIG_HOME:-$HOME/.config}/plangraph/fleet-launch-policy.json`
when no fleet-ops variable or router checkout is present. `host-sync` copies the
policy from a data checkout, and `host-sync --install-host-policy SOURCE` serves
hosts without one. A host with neither a configured location nor an installed
copy refuses named spawns with an error naming that setup step.
