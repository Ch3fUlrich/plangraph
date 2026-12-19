# Spawner remote placement

Placement tests start with a fixture host registry. The
`placed_host_identity_is_scrubbed_by_both_test_entry_points` regression checks
that the host identity exported by the remote spawn and native review launch is
removed by both the pytest fixture and the Rust Python test launcher.

How a spawn reaches another host: named-host exceptions, the host launch
policy every host reads, explicit overflow and the SSH launch. Placement
ranking is in [the spawner](../SPAWNER.md) and
[placement rules](../placement-rules.md).

A spawn request that names a host needs a matching `host_exceptions` row when
the fleet launch policy lists hosts. Routing records the host, a numeric
`D-<n>` decision, and an `until` date in `YYYY-MM-DD` format. The exception
applies through that date in UTC. Spawn admission and explicit overflow use
the same policy as fleet sessions, including the `FLEET_HOST_POLICY` override.
For installed spawners, set `FLEET_HOST_POLICY` to the policy file or
`PLANGRAPH_FLEET_OPS` to the fleet ops directory. `ROUTER_HOME/ops` and an
installed router's adjacent `ops` directory are also recognized. The host
installer (`host-sync`, or `host-sync --install-host-policy SOURCE` on a host
without the router data checkout) writes a mode-0600 copy at
`${XDG_CONFIG_HOME:-$HOME/.config}/plangraph/fleet-launch-policy.json`, which
`pg-spawnd` reads from every host. A missing default file at a configured fleet
ops location means placement is off. Invalid or unreadable policy, and a host
with neither a configured location nor an installed copy, refuse
caller-selected hosts; the refusal names the `host-sync --install-host-policy`
setup step.

Python MCP and explicit overflow require a local `pg-spawnd` that supports
`host check-spawn-host`. Stage the matching Rust helper with the Python
release using the standard host-sync release bundle. Python resolves it on
`PATH`, in `~/.local/bin`, or in the checkout's `rust/target/release`.
Older helpers refuse explicit targets with an upgrade message. Hosts selected
by overflow placement continue through ordinary transport on mixed versions.

SSH overflow uses `overflow.remote_spawn` with per-call nonce begin/end sentinel
lines around the remote spawn JSON. Only the single bracketed JSON receipt is
accepted; shell-init banners, env-file echoes and JSON after the end are ignored.
Missing, repeated or reversed sentinel pairs report `receipt_unbracketed` without
retrying an already acknowledged spawn. Remote stderr stays private, and the
existing credential-shape masking helper masks receipts before stdout exposure.
Before a remote placement starts a native writer, the spawner resolves the
card's `base_ref` in the named checkout. A branch base that origin's same branch contains
stays as named (the worker pins origin's ref, so a stale local `main` never
replaces it). Any other base commit goes to the target: the commits no `origin`
ref contains travel as a bundle, the origin commits it builds on are fetched
there, and the commit lands on a branch `refs/heads/plangraph-placement/<nonce>`
that becomes the writer's `base_ref`. A run that starts from the target checkout
as it is (no `native-codex`, no `--run-worktree`) and names a checkout needs the
target HEAD at that checkout's commit. Both refuse with
`remote HEAD does not match the card commit` otherwise. A review keeps using its
existing exact base/head bundle path.
Unreadable receipts or receipts without a nonblank remote run ID produce a
local tracking ID, `acknowledged_unknown=true` and `status=unknown` on the
selected host; they are never refused or retried.

### Host capacity

Writer and review overflow sends the admitted memory, disk and readiness
snapshot to `pg-spawnd place --overflow-json`. A fresh refusal for the selected
leg excludes that worker. When CPU readings are available, the command ranks
candidates by normalized load and pressure within their readiness tier.
An unavailable placement command produces a fixed refusal.

The launch adapter asks `pg-spawnd place --overflow-compare` when placing a
movable checkout on registered hosts. If the command fails, the adapter uses
the native-writer and review-diff comparison policy. Readiness probes CPU only
after a positive core count and records CPU probe failures as `placement-cpu`.

## Start a writer or review seats

Run the launcher from the dispatch host with a JSON spawn card and a UTF-8
prompt file.

```sh
pg-spawnd writer start writer-card.json brief.md
pg-spawnd seat start part-card.json review-prompt.md
```

Set `cwd` to the writer checkout, or use a native writer card with `repo` and
`run_kind: "native-codex"`. For a seat, set `diff_ref` to the repository and
base plus the full commit SHA in `head` (`head_sha` with a registered
`repo_id`). Include every item assigned to that part in `item_keys`. If
`item_key` is absent, the launcher uses the first key as the primary identity.
The seat launcher requires a green fast-checks receipt for that commit.

The spawner selects the writer route or review seats and applies its host
admission policy. Use the returned JSON receipt to track a writer run or a
group of review seats.
