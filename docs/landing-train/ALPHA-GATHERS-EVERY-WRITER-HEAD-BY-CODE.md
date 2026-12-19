## Alpha intake

This is the retired intake path. New work follows the
[pull request and merge queue rules](../../AGENTS.md#branches-and-landing).

The native writer hands its last committed head to
`plangraph land-train alpha --repo DIR --head SHA --publish yes` on terminal
success or failure. Intake pins the head under `refs/plangraph/alpha-outbox/`,
serializes integration in the repository's Git common directory, and merges in
a detached scratch clone. Mapping fragments for distinct sources merge independently.
The candidate's committed policy must validate before alpha advances. A lone legacy
`.docs-map` conflict can still combine independent additions during rollout.
Conflicting edits to the same source require a resolution. Unresolved conflicts leave alpha in place and record the two heads and paths
under `plangraph/alpha` in the Git common directory. Without `--publish yes`, intake integrates locally. Publication uses Git's regular push hooks.

Published writer intake fetches the remote alpha under the intake lock. A
local alpha can carry pending heads forward when it contains the published
tip. On divergence, intake starts from the published tip and pushes the
exact merged commit. The writer's outbox pin is released after the push.

The affected verification runs after the merge, outside the intake lock. A green
head that contains main can advance `alpha-good`. Writers with an implicit base
start from `refs/heads/alpha-good`, the latest promoted green head. A card that pins outside the alpha line records
`base_reason`. The `alpha.intake` oversight check reports conflicts,
joined check failures, and writer heads that have waited 15 minutes. The
`feeder.error` check reports unused writer places when work has been ready for
15 minutes.

## Main catch-up on landing ticks

An apply-mode `land-train tick` fetches main and the published alpha branch before
consulting main's CI state. It advances alpha to include the observed main
commit under the writer intake lock through a regular push. When local alpha
already contains published alpha, catch-up carries the locally integrated
writer heads into that push. A conflicting path retains alpha's version
when main's full change to that path matches a patch already on alpha. This
preserves unrelated main landings in the same tick. Intake still unions a
lone `.docs-map` conflict. For other unproven conflicts, the durable finding
names both heads and the paths, and the published alpha branch stays in place.

A native writer starting from a moving alpha ref retries its base admission
during the catch-up window. A separately pinned lane still receives the
stale-base diagnostic.
