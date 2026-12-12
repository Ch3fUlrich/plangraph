# The ledger and the runs: details behind steps 5, 6, 11 and 12

Contents: what the ledger is; the plan line; the trial line; keep rules; stop rules;
changes after a result; cheap first; long runs; sources.

## What the ledger is

One append-only file per study, one line per event, each line with a UTC time and a
checksum. Appends take a lock and are flushed to disk. A damaged earlier line is an error;
a torn last line is cut off and logged. Nothing is edited or deleted: a correction is a new
line that names the line it corrects. The reason: an analysis plan that can be changed
quietly after the results are seen turns a test into a search [1].

Use the repository's own ledger writer when it has one. Do not write a second one.

## The plan line (before the first trial of a phase)

- **Hypothesis**: what is expected to improve, by how much, and why.
- **Primary metric and comparison**: one metric, the baseline it is compared with, the
  folds, and the guard metrics that must not get worse.
- **Grid**: every trial in order, with its settings. The count is the budget.
- **Keep rule**: the conditions under which a trial is kept (below).
- **Stop rule**: when the phase ends (below).
- **Inputs**: digests of the data files, the split file, the label files and the code.
- **Seeds and versions**: the seeds of every stochastic step and the package versions.
- **For a simulator**: the statistics to fit and the ones held back, the parameter ranges
  with their source, and the tolerances.

The writer refuses a trial line of a phase that has no plan line, a first plan line of a
phase that already has a trial, and a run whose plan differs from the registered one.
Two later plan lines are allowed and are marked as such: the plan line of a new phase,
and an amendment that names the plan line it changes (see "Changes after a result").
A dry run prints the plan and the remaining trials without opening the data.

## The trial line

Trial id, settings, plan digest, split digest, seed, the metrics (pooled, per unit, per
class, with counts), the decision `kept` or `dropped`, and the rule that decided. A
dropped trial is written with the same care as a kept one: the list of what did not work
is part of the result, and a budget only counts if every trial is on it.

## Keep rules

Write the keep rule as conditions that all must hold, for example:

- the gain in the primary metric over the baseline is at least a stated minimum;
- no guard metric falls by more than a stated amount (other classes, transitions,
  calibration);
- the gain shows in the majority of held-out units, not in one;
- the comparison is on gold labels only.

A rule that only asks for a higher pooled score keeps noise.

## Stop rules

A phase ends when the first of these fires, and the ledger records which:

- **Goal**: the registered target is reached by a kept trial.
- **Budget**: the registered number of trials is used.
- **Plateau**: a stated number of trials in a row gained less than a stated amount.
- **Ceiling**: the score is within the noise of the agreement between raters, or of the
  noise floor of the measurement. More modelling cannot be shown to help; better labels
  or more units can.

After the stop, a new idea needs a new phase with its own plan line. The development
units have then been used for more selection: say in the report how many phases and
trials read them.

## Changes after a result

A changed metric, grid, keep rule or stop rule is an amendment: a new plan line that names
the plan line it changes, the reason and the results that were already seen. The earlier
line stays. Everything after the amendment is labelled exploratory in the report.
Pre-registration separates what was predicted from what was found afterwards [1]; a
template for predictive models exists [2].

## Cheap first (step 6)

1. **Oracle check**: assume the idea works perfectly (the confusion it targets is fully
   repaired) and compute the metric. If the goal is still out of reach, drop the idea.
2. **Smallest falsifying experiment**: one fold, one seed, the plainest form of the idea.
3. **Small batch with a timing**: a few units end to end. Multiply to get the cost of the
   full run and say it before starting.
4. **Then the full run**, once.

Before any neural model: look at the data, score an input-independent baseline, check the
loss at the start, and over-fit a handful of examples to prove the training loop [3].

## Long runs

- **Cache by digest**: features, fold outputs and teacher outputs are stored under the
  digest of their inputs, settings, split and code version, checked on reuse. A cache
  keyed without the code serves old results after a fix.
- **Resume**: each finished trial or fold is published under its final name only when
  complete; a restart skips what is finished and verifies it.
- **Progress**: a counter of finished items that must grow, a heartbeat line, and a cap on
  wall time. A busy processor is not progress.
- **Faster paths**: a compiled, vectorised or GPU version is used only after a test shows
  that it gives the reference result on the same input, with a stated tolerance.
- **Record for each run**: code version, input digests, settings, seeds, environment,
  device, wall time, and the ledger lines it wrote [4].

## Sources

1. Nosek et al. (2018), The preregistration revolution: https://doi.org/10.1073/pnas.1708274114
2. Hofman et al. (2023), Pre-registration for predictive modeling: https://arxiv.org/abs/2311.18807
3. Karpathy (2019), A recipe for training neural networks (practice note, not a study): https://karpathy.github.io/2019/04/25/recipe/
4. Pineau et al. (2021), Improving reproducibility in machine learning research: https://arxiv.org/abs/2003.12206
