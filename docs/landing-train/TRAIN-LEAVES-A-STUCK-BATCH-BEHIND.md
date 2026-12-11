# Accepted-only beta candidates

The landing timer uses each native writer's recorded admission base and exact
accepted head. Parts can carry the base explicitly as `own_base`. The builder
replays only that linear range on main and retains the original reviewed head
and the rebuilt merge parent in the manifest. Verification reconstructs both.
A conflicting range stays in the waiting list with its pinned dependency while
the next counted range is tried.

The first candidate size is four batches. A green train adds a place, up to
eight. A red train halves the cap, down to one. The driver stores review wait
ages and the first split evidence per tested head in the repository's Git
common directory. It reserves at most two active candidate slots and parks a
green candidate when its exact delta acceptance has waited 30 minutes.

`plangraph land-train alpha --accepted --repo DIR --config FILE` cuts the same
counted ranges onto beta. The timer can publish a candidate as a train after
checking the exact live main and part heads.
