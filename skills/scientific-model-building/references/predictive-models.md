# Predictive models: details behind the steps

Contents: labels of mixed quality; splits with few units; selection; metrics and class
imbalance; intervals and comparisons; calibration and the reject option; a teacher with a
second signal; shift between recordings; the frozen bundle; before the claim leaves the repository;
sources.

Numbers in brackets point to the source list at the end. Each rule says what goes wrong
without it.

## Labels of mixed quality (step 2)

- **Give every label source a grade and keep the grade with the label.** Gold: at least
  two raters labelled the window independently, blind to each other and to the model, and
  a rule set beforehand (agreement or adjudication) gave the label. Weak: one rater, a
  rater who saw a proposal, or a rule. Store one column per source and the votes; a merged
  column hides which windows carry which grade.
- **Select and report on gold only.** Keep rules, model choice and the headline read gold
  windows. Weak labels may enter training with a lower weight, a soft target or a loss
  correction estimated from the gold set [14]. Compare gold-only training with combined
  training on the same gold folds; keep the weak labels only if they help there.
- **Disagreement with weak labels never vetoes.** A candidate that agrees with gold and
  disagrees with a single rater may be right. Report the agreement with weak labels as a
  second number and send the disagreements to review.
- **Write a review list.** Rank windows a human should check: the out-of-fold prediction
  contradicts the label with high confidence (likely label error [10]), or the two best
  classes are close (unclear boundary). Ranked review found label errors up to four times
  faster than random review [13]. Add a random sample, so that errors shared by model and
  rater are also found.
- **Do not relabel only where the model disagrees and then score on those labels.** That
  moves the evaluation set toward the model. Relabel a random or a fully covered sample
  blind to the prediction, or weight by the selection probability [15].
- **Keep the votes.** Where several raters labelled a window, the vote distribution is a
  better training target than the majority label [16] and gives the agreement table.
- **The ceiling.** Report agreement between raters as raw agreement, kappa and per-class
  agreement with counts [17]. Example: human sleep scorers agree with kappa 0.76 overall
  and 0.24 on the hardest stage [18], and test sets of ten well-known benchmarks hold at
  least 3.3 % wrong labels on average, enough to change which model looks best [11]. A
  score against one rater that passes the agreement between raters is a warning: the model
  may be learning that rater's habits, and the score cannot show that the model is more
  right. Measure the model and a held-out human against the same consensus instead [19].
- **A second source raises certainty.** A second signal that is present for part of the
  data (a video beside a recording) can confirm labels and can teach (see below). Its
  proposals are checked like labels and are never a model input on their own authority.

## Splits with few units (step 3)

- **Know the usual leaks**: no test set, preprocessing or feature selection on all data,
  copies across the split, train and test that are not independent, a test set from the
  wrong population. A survey found such errors in 17 fields [1].
- **The split unit follows the claim.** New windows of a known recording, new recordings
  of a known subject and new subjects are three claims. Random splits of windows let the
  model learn the unit: reported error was 5.6 % in studies with record-wise splits and
  13 % with subject-wise splits [4]; dependence that is ignored gives "serious
  underestimation of predictive error" [5].
- **One subject supports no subject-wise claim.** Leave-one-block-out inside one subject
  measures new blocks of that subject. Say so in the split file and in the report.
- **Margins.** Windows next to a fold border share context (lags, smoothing, overlapping
  windows). Cut the margin or keep it out of training.
- **Seal the test part by content.** Before the split, list every raw and derived data
  source with its unit, its origin and its absolute time span. Record the sealed periods
  and digests in the split file. Refuse any input whose span overlaps a sealed period,
  whatever file it comes from, and any input that is not on the list or has no span (a
  renamed, re-exported or resampled copy has a new digest but the same hours):
  3.3 % and 10 % of the test images of two image benchmarks had near copies in training,
  and accuracy fell by 9 % to 14 % (relative) without them [8].
- **Open once.** An opening needs a frozen bundle, closed phases and a written go. It
  leaves a marker; a failed opening counts. Repeated looks at a small held-out set fit the
  set itself [7]. Large benchmarks showed little of this [9]; a few blocks are not large.
- **Name the one model the opening scores.** Before the opening, write down which model
  the claim is about. Scoring several candidates on the test part and keeping the best is
  selection again, and an opening spent on a side arm leaves the main model untested.
- **Small samples have wide error bars**: about ±10 % for 100 independent samples, and the
  spread over folds understates it [6]. With ten blocks the sample size is ten.

## Selection (step 8)

- **Nested folds.** Inside each outer training set, choose settings by inner folds, refit
  and score the outer block once. On data with no signal at all, tuning and scoring on the
  same folds gave an error under 30 % (truth 50 %) in 18.5 % to 38 % of data sets; nesting
  removed the bias [2]. The bias is often as large as the difference between methods [3].
- **A campaign is selection too.** When trial after trial is kept by its score on the
  same development blocks, the best trial's score on those blocks is optimistic. Report
  the kept model from blocks that chose nothing, or from the sealed test part.
- **Prefer the plain setting.** Within the noise of the inner folds take the simpler or
  the earlier registered setting; a small grid over-fits the selection less [3].
- **Feature choice and preprocessing are settings.** They are chosen in the inner folds.

## Metrics and class imbalance (step 9)

- Report per-class precision, recall and F1 with the class counts, and the confusion
  table. Accuracy hides a rare class.
- Compute a pooled metric from the pooled out-of-fold predictions, not as the mean of
  per-fold scores; most ways of averaging F1 over folds are biased under imbalance [20].
- A class absent from a held-out unit has an undefined score there, never a success.
- With a rare class, one window can move its recall by many points: give the count beside
  every rate. For ranking quality use precision-recall, not ROC [21].

## Intervals and comparisons (step 9)

- **Resample whole units.** Windows of one block are dependent; a bootstrap over windows
  gives intervals that are too narrow. Resample blocks (or subjects) with replacement and
  recompute the pooled metric.
- **Pair the comparison.** Compute candidate minus baseline inside each resample, on the
  same folds, and give the interval of the difference.
- **No plain t-test over folds.** Folds share training data; there is no unbiased
  estimate of the variance of k-fold cross-validation [22], and tests that ignore it find
  differences that are not there [23].
- **Seeds.** Initialisation, data order and tuning each move the result [24][25]. Repeat
  a stochastic fit over at least three seeds (a default; no published count fits every
  case) and report the spread; average the seeds before comparing.
- With about ten units every interval is rough. Say so; show per-unit results.

## Calibration and the reject option (steps 7 and 13)

- Fit the calibrator (for example one temperature [26]) on training folds only. Check with
  a reliability table and the log loss; give bin counts.
- Choose the reject threshold on development data for a stated target (risk or coverage),
  then freeze it [27]. Report coverage, the error among accepted items, the forced-choice
  score on all items and the coverage per class. A high score on accepted items with a low
  coverage of the rare class is not a success.

## A teacher with a second signal (steps 7 and 13)

- The setting: a second signal exists in training only. A teacher uses it; the student
  learns from labels and the teacher's soft outputs and runs without it [28][29].
- **Out-of-fold teacher outputs.** The teacher that labels a unit for the student was
  fitted without that unit. A teacher that saw the unit hands over memorised labels;
  cross-fitting is the published remedy [30].
- **Rank by the student alone.** The headline is the student without the second signal.
  An arm that needs the signal at scoring time is secondary and falls back to the student
  where the signal is missing.
- **Ablate the mix.** Include teacher weight 0 (hard labels only) in the grid. Keep the
  teacher only if the student gains on gold folds.

## Shift between recordings (step 9)

- A transform fitted on the recording being scored is allowed when it needs no labels
  of that recording, is named in the plan and is the same code in training and in use.
  If scoring starts before the recording is complete, use past data only or a fixed
  transform from training. Statistics that depend on the class mix move with it.
- Show the drop from within-unit to held-out-unit results; in a benchmark of ten data
  sets, results on new hospitals, sites or times were substantially lower each time [31].
- Before a model is updated, compare it with the old one on the earlier recordings.
  Against gold labels this is a guard with a registered limit. Against weak labels it is a
  warning: a loss there goes to the review list and decides nothing.

## The frozen bundle (step 13)

- One bundle: weights, preprocessing parameters, calibration, thresholds, feature order,
  package versions, the digests of code, split, ledger rules and training inputs.
- The deployment path loads the bundle by digest and refuses a mismatch.
- Freeze first, then open the test part with that bundle. A refit after the test (on all
  data, with a new seed) is a new model that nobody evaluated: ship the tested bundle, or
  say plainly that the number belongs to its predecessor.
- Equality test: a stored input scored through the deployment path gives the evaluated
  predictions (bit-equal, or within a stated tolerance across devices). Preprocessing
  that differs between training and use is a common silent failure [32].

## Before the claim leaves the repository

Answer a reporting checklist for model-based science; one with 32 questions was agreed by
19 researchers from several fields [12]. Each answer points to a file or a ledger line.

## Sources

1. Kapoor, Narayanan (2022), Leakage and the reproducibility crisis in ML-based science: https://arxiv.org/abs/2207.07048 ; survey page https://reproducible.cs.princeton.edu/
2. Varma, Simon (2006), Bias in error estimation when using cross-validation for model selection: https://doi.org/10.1186/1471-2105-7-91
3. Cawley, Talbot (2010), On over-fitting in model selection: https://jmlr.org/papers/v11/cawley10a.html
4. Saeb et al. (2017), The need to approximate the use-case in clinical machine learning: https://doi.org/10.1093/gigascience/gix019
5. Roberts et al. (2017), Cross-validation strategies for data with temporal, spatial, hierarchical, or phylogenetic structure: https://doi.org/10.1111/ecog.02881
6. Varoquaux (2018), Cross-validation failure: small sample sizes lead to large error bars: https://arxiv.org/abs/1706.07581
7. Dwork et al. (2015), Generalization in adaptive data analysis and holdout reuse: https://arxiv.org/abs/1506.02629
8. Barz, Denzler (2020), Do we train on test data? Purging CIFAR of near-duplicates: https://arxiv.org/abs/1902.00423
9. Roelofs et al. (2019), A meta-analysis of overfitting in machine learning: https://papers.nips.cc/paper/9117-a-meta-analysis-of-overfitting-in-machine-learning
10. Northcutt, Jiang, Chuang (2021), Confident learning: https://arxiv.org/abs/1911.00068
11. Northcutt, Athalye, Mueller (2021), Pervasive label errors in test sets destabilize machine learning benchmarks: https://arxiv.org/abs/2103.14749
12. Kapoor et al. (2023), REFORMS: reporting standards for machine learning based science: https://arxiv.org/abs/2308.07832
13. Bernhardt et al. (2022), Active label cleaning for improved dataset quality under resource constraints: https://doi.org/10.1038/s41467-022-28818-3
14. Hendrycks et al. (2018), Using trusted data to train deep networks on labels corrupted by severe noise: https://arxiv.org/abs/1802.05300
15. Kossen et al. (2021), Active testing: sample-efficient model evaluation: https://proceedings.mlr.press/v139/kossen21a.html ; Farquhar, Gal, Rainforth (2021), On statistical bias in active learning: https://arxiv.org/abs/2101.11665
16. Fiorillo et al. (2023), Multi-scored sleep databases: how to exploit the multiple-labels in automated sleep scoring: https://doi.org/10.1093/sleep/zsad028
17. Cicchetti, Feinstein (1990), High agreement but low kappa: II. Resolving the paradoxes: https://europepmc.org/article/MED/2189948
18. Lee et al. (2022), Interrater reliability of sleep stage scoring: a meta-analysis: https://doi.org/10.5664/jcsm.9538
19. Stephansen et al. (2018), Neural network analysis of sleep stages enables efficient diagnosis of narcolepsy: https://doi.org/10.1038/s41467-018-07229-3
20. Forman, Scholz (2010), Apples-to-apples in cross-validation studies: https://doi.org/10.1145/1882471.1882479
21. Saito, Rehmsmeier (2015), The precision-recall plot is more informative than the ROC plot on imbalanced datasets: https://doi.org/10.1371/journal.pone.0118432
22. Bengio, Grandvalet (2004), No unbiased estimator of the variance of k-fold cross-validation: https://www.jmlr.org/papers/v5/grandvalet04a.html
23. Nadeau, Bengio (1999), Inference for the generalization error: https://papers.nips.cc/paper/1661-inference-for-the-generalization-error
24. Bouthillier et al. (2021), Accounting for variance in machine learning benchmarks: https://arxiv.org/abs/2103.03098
25. Summers, Dinneen (2021), Nondeterminism and instability in neural network optimization: https://proceedings.mlr.press/v139/summers21a.html
26. Guo et al. (2017), On calibration of modern neural networks: https://arxiv.org/abs/1706.04599
27. Geifman, El-Yaniv (2017), Selective classification for deep neural networks: https://arxiv.org/abs/1705.08500
28. Vapnik, Vashist (2009), A new learning paradigm: learning using privileged information: https://doi.org/10.1016/j.neunet.2009.06.042
29. Lopez-Paz et al. (2016), Unifying distillation and privileged information: https://arxiv.org/abs/1511.03643
30. Dao et al. (2021), Knowledge distillation as semiparametric inference: https://arxiv.org/abs/2104.09732
31. Koh et al. (2021), WILDS: a benchmark of in-the-wild distribution shifts: https://arxiv.org/abs/2012.07421
32. Sculley et al. (2015), Hidden technical debt in machine learning systems: https://papers.nips.cc/paper/5656-hidden-technical-debt-in-machine-learning-systems
