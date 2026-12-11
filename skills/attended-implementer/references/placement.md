# Placement

Read before you start a job that needs memory, CPU or disk, and at each oversight beat.

## Contents

- Measure
- Place
- Spread finding

## Measure

Per host, from the host itself (through the spawner's host health,
`plangraph_agent_health`, or a short remote command):

- available memory: `free -m`, the `available` column;
- swap in use: `free -m`, the swap row; any swap use on a host is a warning;
- load against cores: `uptime` load average divided by `nproc`;
- free disk on the work volume: `df -h <worktrees dir>` against the disk floor in the site file.

Read the numbers the same turn you place; a number from an earlier beat is history.

## Place

- Pick the host with the most available memory that has free disk above its floor and load below
  its core count. The controller is last: it runs the keeper.
- The brief names the host in its "where it runs" field. A brief without it is not sent.
- A job on a connected host works in a scratch clone (`git clone` or a worktree on that host),
  with its own `CARGO_TARGET_DIR`, and removes it when it reports. Never run in a live checkout.
- Sessions that need a checkout and tests are launched there through the spawner
  (`plangraph_agent_spawn`, `plangraph_session_launch`) with the host set, not as subagents of
  your own process.
- On the controller no in-process Claude subagent runs; the attended session only reads, thinks and edits.

## Spread finding

Compare the hosts each beat. A host with under a quarter of its memory available while another
has more than three quarters free is a finding. File a lesson row whose fix is a change of the
spawner's placement (an item), not a rule you apply by hand each time, and report the numbers
with their time.
