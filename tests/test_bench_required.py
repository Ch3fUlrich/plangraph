import json
from pathlib import Path
import sqlite3
import subprocess
import sys
from dataclasses import replace

import pytest

from plangraph.planner.legs import DEFAULT_LEGS, TIERS
from plangraph.planner import routing

POLICY = tuple(l for l in DEFAULT_LEGS if set(l.roles) & {"implement", "review"})


def plan(**kwargs):
    return routing.plan_spawn({"estimate_tokens": 1000}, role="implement",
                              leg_reader=lambda *a, **k: {"state": "available", "evidence": None},
                              **kwargs)

WRITERS = tuple(plan().legs)


def rows(legs):
    return {l.model: {"model_id": l.model, "aa_intelligence": 45,
                      "cost_per_task_usd": 0, "verified_tok_per_s": 10} for l in legs}


@pytest.mark.parametrize("as_list", [False, True])
def test_missing_ranked_last_in_tier(as_list, monkeypatch):
    reviewers = tuple(replace(WRITERS[0], id=f"review-{i}", model=f"test/review-{i}",
                              family=family, roles=("review",), tier="subscription")
                      for i, family in enumerate(("gpt", "claude", "gemini")))
    monkeypatch.setattr("plangraph.planner.legs.DEFAULT_LEGS", reviewers)
    # Input order must differ from ranked order to catch a review tiebreak
    # that accidentally restores the original legs instead of the ranked legs.
    def review_plan(**kwargs):
        return routing.plan_spawn({"estimate_tokens": 1000}, role="review",
                                  writer_families=("glm",), legs=reviewers[::-1],
                                  leg_reader=lambda *a, **k: {"state": "available", "evidence": None},
                                  **kwargs)
    data = rows(reviewers[:0:-1])
    # Unequal scores force ranking to reverse the measured input/row order.
    data[reviewers[1].model]["aa_intelligence"] = 60
    p = review_plan(benchmark=list(data.values()) if as_list else data)
    assert p.gaps == ({"leg": reviewers[0].id, "model": reviewers[0].model,
                       "reason": "no benchmark row"},)
    assert any(reviewers[0].id in r and "no benchmark row" in r for r in p.reasons)
    assert [l.id for l in p.legs if l.tier == "subscription"] == [
        reviewers[1].id, reviewers[2].id, reviewers[0].id]
    assert p.to_dict()["gaps"] == p.gaps
    assert not review_plan(benchmark=rows(reviewers)).gaps


@pytest.mark.parametrize('as_list', [False, True])
def test_equal_score_review_siblings_preserve_input_order(as_list, monkeypatch):
    reviewers = tuple(replace(WRITERS[0], id=f'review-{i}', model=f'test/review-{i}',
                              family='claude', roles=('review',), tier='subscription')
                      for i in range(2))
    monkeypatch.setattr('plangraph.planner.legs.DEFAULT_LEGS', reviewers)
    data = rows(reviewers)
    # Equal intelligence scores, but the speed tiebreak prefers row order;
    # same-family seats must still retain the reversed operator input order.
    data[reviewers[0].model]['verified_tok_per_s'] = 100
    p = routing.plan_spawn(
        {'estimate_tokens': 1000}, role='review', writer_families=('gpt',),
        legs=reviewers[::-1], benchmark=list(data.values()) if as_list else data,
        leg_reader=lambda *a, **k: {'state': 'available', 'evidence': None})
    assert not p.gaps
    assert p.p_source == 'benchmark'
    assert p.legs == reviewers[::-1]


def test_absent_explicit_operator_order():
    p = plan()
    # Request bounds reflect the active providers fixture, so compare operator order by leg ID.
    assert tuple(leg.id for leg in p.legs) == tuple(leg.id for leg in WRITERS)
    assert p.p_source == "operator-order"
    assert {g["leg"] for g in p.gaps} == {l.id for l in POLICY if 'implement' in l.roles and not l.disabled}
    assert "benchmark data absent" in p.reasons


@pytest.mark.parametrize("data", [None, rows(WRITERS[1:])])
def test_strict_names_missing(data):
    # D-6310: the missing first writer is effort-qualified Sol medium.
    with pytest.raises(routing.SpawnRefused, match=r"benchmark rows missing: .*cx-gpt-6\.2-sol-medium") as exc:
        plan(benchmark=data, strict=True)
    assert {g["leg"] for g in exc.value.gaps} == {
        l.id for l in POLICY if 'implement' in l.roles and not l.disabled and not l.benchmark_optional
        and (data is None or l.model not in data)}


def database(path, models, table="catalog_benchmarks"):
    with sqlite3.connect(path) as conn:
        conn.execute(f"CREATE TABLE {table} (model_id TEXT, aa_intelligence REAL)")
        conn.executemany(f"INSERT INTO {table} VALUES (?, 45)", [(m,) for m in models])
    return path


@pytest.mark.parametrize("table", ["catalog_benchmarks", "model_benchmarks"])
def test_read_only_loader(tmp_path, table):
    path = database(tmp_path / "bench.db", [WRITERS[0].model], table)
    before = path.read_bytes()
    data, errors = routing.benchmark_rows_from_db(path)
    assert not errors and data[WRITERS[0].model]["aa_intelligence"] == 45
    assert path.read_bytes() == before


def test_provider_qualified_rows_reach_legs_and_missing_stays_eligible(tmp_path):
    from plangraph.planner.benchmarks import benchmark_rows_from_db
    measured = next(l for l in DEFAULT_LEGS if l.id == 'agy-gemini-4-hydrogen-medium')
    missing = next(l for l in DEFAULT_LEGS if l.id == 'opencode-go-deepseek-v4-flash')
    path = database(tmp_path / 'bench.db', [f'{measured.harness}/{measured.model}'])
    before = path.read_bytes()
    data, errors = benchmark_rows_from_db(path)
    assert not errors
    assert data[measured.model]['aa_intelligence'] == 45
    p = routing.plan_spawn(
        {'estimate_tokens': 1000}, role='review', writer_families=('gpt',),
        legs=(measured, missing), benchmark=data,
        leg_reader=lambda *a, **k: {'state': 'ok', 'evidence': None})
    assert {l.id for l in p.legs} == {measured.id, missing.id}
    assert p.gaps == ({'leg': missing.id, 'model': missing.model,
                       'reason': 'no benchmark row'},)
    assert {d['leg']: d['p_source'] for d in p.candidates} == {
        measured.id: 'measured', missing.id: 'prior'}
    assert not any(measured.id in reason and 'no benchmark row' in reason for reason in p.reasons)
    assert path.read_bytes() == before


def test_exact_benchmark_rows_win_and_unmeasured_legs_are_not_filled(tmp_path):
    bare = tuple(l for l in DEFAULT_LEGS if '/' not in l.model)
    path = database(tmp_path / 'bench.db', [f'{l.harness}/{l.model}' for l in bare])
    with sqlite3.connect(path) as conn:
        conn.execute('INSERT INTO catalog_benchmarks VALUES (?, 60)', (bare[0].model,))
    data, errors = routing.benchmark_rows_from_db(path)
    assert not errors
    assert data[bare[0].model]['aa_intelligence'] == 60
    for leg in bare[1:]:
        assert data[leg.model] == data[f'{leg.harness}/{leg.model}']
    assert 'opencode/big-pickle' not in data


def test_missing_table_and_file(tmp_path):
    path = tmp_path / "empty.db"
    sqlite3.connect(path).close()
    for p in (path, tmp_path / "missing.db"):
        data, errors = routing.benchmark_rows_from_db(p)
        assert data == {} and errors
        assert str(p) in errors[0]
    assert not (tmp_path / "missing.db").exists()


def gate(*paths, json_output=False):
    command = [sys.executable, str(Path(__file__).resolve().parents[1] / "tools/bench_gate.py")]
    for path in paths:
        command.extend(["--db", str(path)])
    return subprocess.run(command + (["--json"] if json_output else []), capture_output=True, text=True)


def test_gate_complete_short_and_two_databases(tmp_path):
    models = list(dict.fromkeys(l.model for l in POLICY))
    missing_writer = WRITERS[0].model
    complete = database(tmp_path / "complete.db", models)
    short = database(tmp_path / "short.db", [m for m in models if m != missing_writer])
    assert gate(complete).returncode == 0
    result = gate(short)
    assert result.returncode == 1 and missing_writer in result.stdout
    result = gate(complete, short, json_output=True)
    assert result.returncode == 1
    evidence = json.loads(result.stdout)
    assert str(short) in result.stdout and missing_writer in result.stdout
    assert len(evidence["databases"]) == 2


def test_gate_unreadable(tmp_path):
    path = tmp_path / "bad.db"
    path.write_text("not sqlite")
    assert gate(path).returncode == 2
    assert gate(tmp_path / "missing.db").returncode == 2


def test_gate_import_guard():
    import runpy
    runpy.run_path(str(Path(__file__).resolve().parents[1] / "tools/bench_gate.py"), run_name="import_guard")


def test_review_gaps_include_filtered_policy_legs():
    reviewers = tuple(l for l in POLICY if "review" in l.roles)
    missing = next(leg for leg in reviewers if leg.disabled is None)
    p = routing.plan_spawn({"estimate_tokens": 1000}, role="review",
                           legs=reviewers, writer_families=(missing.family,), benchmark=rows(tuple(l for l in reviewers if l != missing)),
                           leg_reader=lambda *a, **k: {"state": "available", "evidence": None})
    assert p.gaps == ({"leg": missing.id, "model": missing.model, "reason": "no benchmark row"},)
    with pytest.raises(routing.SpawnRefused, match=missing.id):
        routing.plan_spawn({"estimate_tokens": 1000}, role="review", strict=True,
                           legs=reviewers, writer_families=(missing.family,), benchmark=rows(tuple(l for l in reviewers if l != missing)))


def test_duplicate_rows_counted(tmp_path):
    model = WRITERS[0].model
    path = database(tmp_path / "duplicates.db", [model, model], "model_benchmarks")
    data, errors = routing.benchmark_rows_from_db(path)
    assert not errors and data[model]["benchmark_row_count"] == 2


@pytest.mark.parametrize("strict,measured", [(True, False), (False, False), (True, True)])
def test_review_route_declares_unmeasured_agy_leg_without_blocking_strict_review(
        tmp_path, strict, measured):
    from plangraph.spawner.bench_entry import benchmark_options

    pending = next(leg for leg in DEFAULT_LEGS if leg.id == "agy-gpt-oss-120b")
    control = next(leg for leg in DEFAULT_LEGS if leg.id == "agy-gemini-4-hydrogen-medium")
    model_ids = [f"{control.harness}/{control.model}"]
    if measured:
        model_ids.append(f"{pending.harness}/{pending.model}")
    db = database(tmp_path / "coverage.db", model_ids)
    options = benchmark_options(strict, str(db))
    plan = routing.plan_spawn(
        {"estimate_tokens": 1000}, role="review", writer_families=("mimo",),
        legs=(pending, control), benchmark=options["benchmark"], strict=options["require_bench"],
        catalog_rows=(), leg_reader=lambda *a, **k: {"state": "available", "evidence": None},
    )

    assert control in plan.legs
    candidate = next(candidate for candidate in plan.candidates if candidate["leg"] == pending.id)
    if measured:
        assert pending in plan.legs and candidate["p_source"] == "measured"
        assert plan.gaps == ()
    else:
        assert (pending in plan.legs) is (not strict)
        assert candidate["p_source"] == "prior"
        assert candidate.get("reason") == ("benchmark_unmeasured" if strict else None)
        assert plan.gaps == ({"leg": pending.id, "model": pending.model,
                              "reason": "explicitly unmeasured"},)
