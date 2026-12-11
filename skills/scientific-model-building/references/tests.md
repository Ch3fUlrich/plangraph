# Tests for model code: details behind step 10

Contents: known-truth tests; leakage guards that fire; equality tests; tests that cannot
fail; reasons on failure; simulator models; sources.

A model result is only as good as the code that produced it. These tests are small, use
synthetic data and run in seconds; none of them needs the real data.

## Known-truth tests

- **Planted signal is recovered.** Generate data with a known rule (class means, a known
  boundary, a known state sequence) plus noise. The fitted model must reach a score near
  the one the generator allows, and a model with the signal removed must not.
- **No signal gives chance.** Shuffle the labels inside each unit, or generate features
  that are independent of the labels, and run the whole pipeline including tuning. The
  result must be chance within its interval. A pipeline that scores above chance here
  leaks: on such data (true error 50 %), tuning and scoring on the same folds gave an
  error under 30 % in 18.5 % and 38 % of data sets for two classifiers [1].
- **Unit identity is not the label.** Give every unit one random label for all its
  windows. A split by unit must give chance; a split by window will not, which shows what
  the window split would have measured.
- **Metrics on hand-made tables.** Check each metric, the pooled score and the bootstrap
  on a confusion table small enough to compute by hand, with a class absent from one unit.
- **Planted label noise is found.** Flip a known share of labels; the review list must
  hold a clearly larger share of flipped windows than a random list of the same length.

## Leakage guards that fire

Every guard ships with two tests: one where it passes and one where it fires. Guards and
the input that must make each of them raise:

- fold scope: a fit is handed a held-out unit;
- stacked stage: an input column was produced by a model that saw the unit;
- preprocessing: a scaler or selector is fitted on rows outside the training fold;
- sealed test part: any read of it without the one-time permission; a second opening;
- copies: a renamed copy and a re-exported copy (new digest, same hours) of a sealed
  period; an input that is not on the source list or has no time span;
- label grade: a weak-label column passed where gold is required;
- forbidden inputs: a column that carries the label, an unverified proposal or metadata
  that identifies the unit;
- ledger: a trial without a plan line, a plan that differs from the registered one, a
  trial after the phase closed, a trial beyond the budget;
- bundle: a digest that does not match, a missing preprocessing parameter.

A guard that scans files or columns declares what it scans, and a test asserts that the
list covers every reader and writer; a guard over an empty list passes and proves nothing.

## Equality tests

- **Faster path equals reference path** on the same input: compiled against plain,
  vectorised against loop, GPU against CPU. State the tolerance and why (bit-equal for
  integer and decision outputs; a stated relative tolerance for floating-point sums,
  whose order differs between devices).
- **Bundle equals evaluation**: the frozen bundle, loaded through the deployment path,
  reproduces the stored evaluated predictions for a stored input.
- **Resume equals fresh run**: apart from time, checksum and duration fields, an
  interrupted and resumed run gives the same ledger lines
  and results as an uninterrupted one.
- **Same seed, same result**; a different seed gives a result inside the reported spread.

## Tests that cannot fail

Before trusting a test, ask what broken code would still pass it. Typical cases:

- it checks shape, type or finiteness only;
- it compares the code with itself (a gradient of its own loss, a round trip);
- its tolerance is wider than the effect it is meant to see;
- its fixture builds a state that production never has;
- it patches the function that reads a setting instead of the setting.

Break the code on purpose once (flip a sign, shift an index by one window, let the test
block into training) and see the test go red. Keep that as the firing test.

## Reasons on failure

Every assertion says what rule was broken and which unit, fold or column broke it, so that
a red test can be acted on from the log alone. An exception raised by a guard names the
guard. A run that stops early writes the reason before it exits.

## Simulator models

- **Recovery, calibration, coverage**: draw parameters from the prior, simulate, infer,
  and check that the true values fall inside the stated intervals as often as stated.
  Simulation-based calibration is the standard check [2]. Posteriors from neural
  inference are often too narrow, so a passed check on one bank is not enough [3].
- **A second, simple method** (rejection sampling on a small bank) must agree with the
  trained one where it can run.
- **Misspecification**: calibration uses data from the simulator itself. It cannot show
  that the simulator matches reality, and inference on data the simulator cannot produce
  fails without warning [4]. Run the prior-predictive check on real data first.
- **Why a distribution and several families**: in 17 models of one field, fits to data
  left single parameters poorly constrained while predictions stayed tight, so
  predictions, not parameters, carry the result [5]. A set of models that fit is read by
  what all of them share and where they split, and the split points to the next
  measurement [6]. Model checking and comparison are steps of the workflow, not extras [7].

## Sources

1. Varma, Simon (2006), Bias in error estimation when using cross-validation for model selection: https://doi.org/10.1186/1471-2105-7-91
2. Talts et al. (2018), Validating Bayesian inference algorithms with simulation-based calibration: https://arxiv.org/abs/1804.06788
3. Hermans et al. (2022), A trust crisis in simulation-based inference? Your posterior approximations can be unfaithful: https://arxiv.org/abs/2110.06581
4. Cannon, Ward, Schmon (2022), Investigating the impact of model misspecification in neural simulation-based inference: https://arxiv.org/abs/2209.01845
5. Gutenkunst et al. (2007), Universally sloppy parameter sensitivities in systems biology models: https://doi.org/10.1371/journal.pcbi.0030189
6. Macke, Gedon, Wahl (2026), Teaching AI to build scientific models: https://www.anthropic.com/research/teaching-ai-to-build-scientific-models
7. Gelman et al. (2020), Bayesian workflow: https://arxiv.org/abs/2011.01808
