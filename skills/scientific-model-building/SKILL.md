---
name: scientific-model-building
description: Build, fit, compare and test a model whose result will be stated as a finding, either a predictive model (classifier, regressor) or a simulator fitted to measurements. Use when planning a model experiment, choosing a split, metric or baseline, tuning or comparing models, handling labels of mixed quality, freezing a model for use, or reviewing a claim that rests on a model.
---

You build or judge a model that somebody will rely on. Work through the steps in order.
Tick a step only with its evidence (a file, a ledger line, a test name); write down a step
you skip, with the reason. A step that is not ticked is an open risk in the report.

A **predictive model** learns labels or values from data: also read
`references/predictive-models.md` before step 2. A **simulator model** produces data from
parameters and is fitted to measurements: it also follows the twelve rules below.

Measuring an effect: `skills/evidence-acquisition/SKILL.md`. Reading the literature:
`skills/research/SKILL.md`. The page per experiment: `skills/experiment-pages/SKILL.md`.

## Before the first fit

1. **Write the claim and its unit.** One sentence: what the model must do, and on which
   new data. Name the unit that repeats (subject, site, recording, block). Windows cut from
   one recording are one unit, so the claim holds only for units like the tested ones.
2. **Grade the labels and find the ceiling.** List every label source with who made it and
   how it was checked. Labels that several raters gave independently are the yardstick
   (gold); weaker labels may add training data but decide no keep and no headline. Measure
   how well raters agree: a score above that agreement cannot be told apart from copying
   one rater's habits.
3. **Split by the unit, then seal a test part.** Do it before any feature is looked at.
   Hold out whole units. List every data source with its origin and time span; refuse an
   input that overlaps a sealed period (the same hours in another file or export) or that
   is not on the list. Open the test part once.
4. **Score the baselines first.** Chance, the simplest model and the model in use today,
   on the development units of that split, with one metric. Then make the error budget:
   which confusion costs most, and how far a perfect fix of it would move the metric. A
   gain means a gain over these.
5. **Register the plan in an append-only ledger.** Hypothesis, primary metric, comparison,
   the ordered grid, the keep rule, the trial budget, the stop rule and the digests of the
   inputs, all before the first trial. A rule changed after a result is a new ledger line
   that says so, and what follows it is exploratory. Read `references/ledger-and-runs.md`
   when you write the plan or start a long run.
6. **Try to kill the idea cheaply.** Run the smallest experiment that could show the idea
   cannot work, then a small batch with a timing, and only then the full run. Cache what
   is computed twice, make the run resumable and let it print progress.

## While fitting

7. **Fit everything inside the fold.** Scaler, feature selection, calibrator, threshold,
   teacher and every stacked stage see only the training units of that fold. A stage that
   reads another model's output gets out-of-fold output, or it learns memorised labels.
8. **Keep selection apart from the headline.** Choose settings in inner folds; the outer
   folds or the sealed test part give the number. A model picked by its score on a set of
   blocks reports its result from other blocks. Count every look at a held-out score.
   Decide beforehand which one model the test opening scores.
9. **Compare paired, with intervals over units.** Score candidate and baseline on the same
   folds. Give the difference with an interval from resampling whole units, per-class and
   per-unit results with their counts, and the spread over seeds.
10. **Test the code as part of the claim.** Synthetic data with a known truth is recovered;
    labels shuffled within units give chance; every leakage guard has a test that makes it
    fire; a faster path equals the reference path. Read `references/tests.md` when you
    write or review these tests, or check a simulator's inference.
11. **Record every trial.** Kept or dropped, each trial is one ledger line with its
    settings, digests, seed and metrics. Each part that stays in the model has an ablation
    that shows what it adds.

## Stop, ship, report

12. **Stop by the registered rule.** Goal reached, budget used, plateau, or the ceiling of
    step 2. A plateau below the goal is a result; a new idea is a new registered phase.
13. **Ship what was evaluated.** Freeze model, preprocessing, calibration, thresholds and
    versions in one bundle with digests. Score a stored input through the deployment path
    and compare it with the evaluated predictions. A model that had a second signal in
    training only is scored without it.
14. **Report each claim with its evidence.** Number, interval, count of units and the
    ledger line or file behind it; every dropped trial; what the experiment does not show.

## Simulator models: twelve rules

1. **The model ends in the measurements.** Simulate through the same observation and
   analysis code as the real data, so simulated and measured statistics can be compared.
2. **One simulator, one owner.** Every fit and check calls it; nobody keeps a copy.
3. **Write before fitting**: the statistics to fit and the ones held back, parameter
   ranges with their source, tolerances, versions and seeds. They go into the plan line
   of step 5; `references/ledger-and-runs.md` lists the fields.
4. **Prior-predictive check first.** Simulate from the ranges and stop if the simulator
   cannot produce data like the real data.
5. **Test the inference on simulated data with a known answer** (recovery, calibration,
   coverage), with a simple second method beside it.
6. **Report a distribution of fitting parameter sets, never one.** A parameter has
   meaning only where all fitting sets agree.
7. **Fit more than one structurally different family.** A claim holds when all fitting
   families share it.
8. **Perturb every fitting model** by a list written first; report where they agree and
   where they split.
9. **Cross-check every parameter and outcome** against independent work, in one table.
10. **Keep the statistical unit of the project.** Posterior width is not variability
    between units.
11. **Word it modestly**: "in the models that fit these statistics". A passed check does
    not prove a model.
12. **Choose the next measurement where the fitting models disagree most.**

Two limits to carry into every report. A set of fitting models is evidence only for what
all of them share; it is not independent evidence, because the models share data and
assumptions. A wrong simulator gives a confident wrong posterior: calibration on
simulated data says nothing about the fit to real data.

## Report

Max 20 lines: the claim and unit; steps ticked with their evidence; steps skipped with the
reason; the headline number with interval, unit count and baseline difference; the ledger
path; what the result does not show; what you did not finish.
