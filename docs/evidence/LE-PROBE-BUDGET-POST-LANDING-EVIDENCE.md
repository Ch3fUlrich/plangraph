# LE-PROBE-BUDGET-POST-LANDING-EVIDENCE

Item `plangraph:LE-PROBE-BUDGET-POST-LANDING-EVIDENCE`. The named regression is
`tests/test_leg_probe_budget.py::test_probe_budget_inside_a_spawn_is_below_the_admission_window`.
Commit `29a8edb06` split the probe tests into their own file on November 24, 2026.

The November 24 sample contains hosted Tests workflow runs created from
2026-11-24T04:00Z on `main` pushes or `land/train-*` pull requests. A read-only
December 2 audit revalidated the distinct run IDs, recorded attempts, selector
outcomes and per-shard job conclusions without starting CI.

## Eligibility and execution evidence

All 22 exact heads contain `29a8edb06` and the same six-case probe test
blob, `439d8c37261b4cd487d3b0c2c1a0bb1fa6d79d9c`. The file has no skip,
integration or shard-group markers. The four exact workflow versions run
`python -m pytest -q -n auto --dist loadgroup --durations=30 tests` for the
observed `full=true` selector. The three hosted SQLite shards completed on each
run. The two shard-selector versions hash the node ID with SHA-256 and take the
first eight bytes modulo three. Those workflows did not configure duration-map or quarantine filtering for
the sampled SQLite jobs. The named regression maps to shard 1
(one-based), which succeeded on all 22 attempts. Other cases in the same file
span shards 1, 2 and 3.

Execution of the named regression is inferred from exact source, full suite
selection, shard membership and successful shard completion. Quiet pytest logs
do not print an individual success line for the named case. A separate shard
failed an unrelated test and remains in the sample. Reruns keep their recorded
attempt number and count once per run ID.

## Runs (22 eligible)

| run id | attempt | ref | shard job ids (1, 2, 3) | runner ids | shards |
|---|---|---|---|---|---|
| 45338475207 | 1 | train 32 | 138256164208, 138256164314, 138256164322 | 1000061974, 1000061977, 1000061979 | pass |
| 45340810098 | 1 | train 33 | 138263828149, 138263828144, 138263828115 | 1000061989, 1000061990, 1000061995 | pass |
| 45344565373 | 2 | main | 138292719990, 138292720128, 138292720028 | 1000062343, 1000062346, 1000062344 | pass |
| 45365578178 | 1 | train 34 | 138346388054, 138346388142, 138346387975 | 1000062716, 1000062721, 1000062714 | pass |
| 45365882966 | 1 | train 35 | 138347516098, 138347516204, 138347516059 | 1000062731, 1000062735, 1000062729 | pass |
| 45370719249 | 1 | train 101 | 138364129868, 138364129796, 138364129831 | 1000062755, 1000062748, 1000062751 | pass |
| 45376229123 | 1 | main | 138383290919, 138383290858, 138383290872 | 1000062784, 1000062779, 1000062781 | pass |
| 45376508081 | 1 | train 37 | 138384207088, 138384207031, 138384207009 | 1000062803, 1000062799, 1000062795 | pass |
| 45376763871 | 1 | train 38 | 138385141314, 138385140983, 138385140981 | 1000062820, 1000062815, 1000062812 | pass |
| 45382096214 | 1 | main | 138403557916, 138403557884, 138403557932 | 1000062833, 1000062837, 1000062836 | pass |
| 45382435951 | 1 | train 39 | 138404812158, 138404812137, 138404812184 | 1000062848, 1000062853, 1000062851 | pass |
| 45385108859 | 1 | train 40 | 138414025172, 138414025052, 138414025232 | 1000062869, 1000062871, 1000062867 | pass |
| 45386891895 | 1 | main | 138420125454, 138420125426, 138420125672 | 1000062882, 1000062884, 1000062891 | pass |
| 45389876685 | 1 | train 41 | 138430574411, 138430574410, 138430574878 | 1000062901, 1000062906, 1000062908 | pass |
| 45392098779 | 1 | train 102 | 138438342748, 138438342538, 138438342480 | 1000062924, 1000062923, 1000062915 | pass |
| 45392469247 | 1 | train 42 | 138439622602, 138439622501, 138439622474 | 1000062934, 1000062936, 1000062933 | 1 shard failed, other test |
| 45392622072 | 1 | train 43 | 138440133096, 138440133036, 138440133055 | 1000062957, 1000062950, 1000062952 | pass |
| 45395250720 | 1 | train 44 | 138449334668, 138449334554, 138449334531 | 1000062977, 1000062976, 1000062971 | pass |
| 45395621361 | 1 | main | 138450572999, 138450572908, 138450573061 | 1000062987, 1000062983, 1000062988 | pass |
| 45395984814 | 1 | train 45 | 138451912137, 138451912243, 138451912138 | 1000063005, 1000063009, 1000063004 | pass |
| 45397812809 | 1 | train 46 | 138458306095, 138458306129, 138458306017 | 1000063026, 1000063025, 1000063024 | pass |
| 45415062523 | 1 | train 47 | 138519019851, 138519019831, 138519019739 | 1000063054, 1000063057, 1000063059 | pass |

## Failures

The named regression has 22 eligible shard-1 successes by suite evidence and
zero reported failures. The failed shard belonged to run 45392469247, job
138439622474 (shard 3). The failed case was
`tests/test_changelog_fragments.py::test_tracked_tree_has_no_case_only_duplicate_paths`.
The failed log contained zero mentions of `test_leg_probe_budget`.

Train 36 (45374976754) was cancelled before the shards finished. Lane runs fell
outside the main and train cohort.
