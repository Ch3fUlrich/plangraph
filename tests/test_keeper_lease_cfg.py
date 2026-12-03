"""SU-LEASE-CFG: daemon construction applies loaded lease and alert settings."""
from types import SimpleNamespace
from unittest.mock import Mock

import pytest

from keeper_util import seed, to_in_review
from test_keeper_config import write_config
from plangraph.keeper import config, daemon, evidence_decisions, timing
from plangraph.keeper.store import DEFAULT_LEASE_S, LEASE_WARN_S, REVIEW_OVERDUE_S


@pytest.fixture
def configured_store(w, tmp_path):
    def build(data):
        cfg = config.load_config(write_config(tmp_path, data))
        store = daemon._make_store(w.conn, cfg)
        store.clock = w.clock
        store.verifiers = w.verifiers
        w.store = store
        return store
    return build


def test_daemon_applies_claim_preflight_budget(configured_store):
    assert configured_store({}).claim_preflight_s == 30
    assert configured_store({"claim_preflight_s": 9}).claim_preflight_s == 9


@pytest.mark.parametrize("outer_budget, elapsed, expect", [(30, 8, 7), (4, 5, 4), (30, 1, 7)])
def test_go_row_snapshot_respects_configured_read_budget(
        configured_store, monkeypatch, outer_budget, elapsed, expect):
    store = configured_store({"decisions_file": "decision-fixture.md", "go_row_read_timeout_s": 7})
    clock = Mock(return_value=100)
    monkeypatch.setattr(timing, "time", SimpleNamespace(monotonic=clock))
    timeouts = []

    def read(path):
        timeouts.append(timing.io_timeout(60))
        clock.return_value += elapsed
        return "| D-1 | demo | demo:A scope changed |"

    monkeypatch.setattr(evidence_decisions, "read_decisions_origin", read)
    with timing.io_budget(outer_budget):
        snapshot = store._decision_snapshot(["demo:A"])
        assert timing.io_timeout(60) == max(0, outer_budget - elapsed)
    assert timeouts == [expect]
    if elapsed >= expect:
        assert snapshot is None
    else:
        assert snapshot["texts"] == {"D-1": "demo:A scope changed"}
    assert timing.io_timeout(60) == 60


def test_daemon_run_builds_store_through_make_store(tmp_path, monkeypatch):
    cfg = config.load_config(write_config(tmp_path, {"default_lease": 600}))
    conn, lock = Mock(), Mock()
    marker = RuntimeError("store construction reached")
    make_store = Mock(side_effect=marker)
    monkeypatch.setattr(daemon.kdb, "lock_keeper", lambda *a, **kw: lock)
    monkeypatch.setattr(daemon.kdb, "open_db", lambda *a, **kw: conn)
    monkeypatch.setattr(daemon, "_make_store", make_store)
    make_server = Mock(side_effect=AssertionError("server must not start"))
    monkeypatch.setattr(daemon.api, "make_server", make_server)

    with pytest.raises(RuntimeError, match="^store construction reached$") as exc:
        daemon.run(cfg)

    assert exc.value is marker
    make_store.assert_called_once_with(conn, cfg)
    make_server.assert_not_called()
    conn.close.assert_called_once_with()
    lock.release.assert_called_once_with()


@pytest.mark.parametrize("data, seconds", [({"default_lease": 600}, 600), ({}, 7200)])
def test_daemon_config_sets_new_claim_lease(w, configured_store, data, seconds):
    store = configured_store(data)
    (key,) = seed(w, [("A", [])])
    out = store.claim(w.p("l1main"), key)
    expected = store._iso(w.clock() + seconds)
    assert out["lease_until"] == expected
    assert store.show(w.p("reader"), key)["lease_until"] == expected


def test_absent_settings_keep_config_and_store_defaults(configured_store, tmp_path):
    cfg = config.load_config(write_config(tmp_path, {}))
    store = configured_store({})
    assert cfg.default_lease == store.default_lease == DEFAULT_LEASE_S == 7200
    assert cfg.lease_warn_s == store.lease_warn_s == LEASE_WARN_S == 900
    assert cfg.review_overdue_s == store.review_overdue_s == REVIEW_OVERDUE_S == 14400


def test_config_lease_warning_changes_alert_reader(w, configured_store):
    store = configured_store({})
    (key,) = seed(w, [("A", [])])
    store.claim(w.p("l1main"), key, lease_s=1200)
    assert store.alerts(w.p("reader"))["lease_expiring"] == []
    store = configured_store({"lease_warn_s": 1800})
    assert [item["key"] for item in store.alerts(w.p("reader"))["lease_expiring"]] == [key]


def test_config_review_overdue_changes_alert_reader(w, configured_store):
    store = configured_store({})
    (key,) = seed(w, [("A", [])])
    to_in_review(w, key)
    w.clock.advance(1201)
    assert store.alerts(w.p("reader"))["review_overdue"] == []
    store = configured_store({"review_overdue_s": 600})
    assert store.alerts(w.p("reader"))["review_overdue"] == [key]


def test_configured_heartbeat_still_never_shortens(w, configured_store):
    store = configured_store({"default_lease": 600})
    (key,) = seed(w, [("A", [])])
    claim = store.claim(w.p("l1main"), key, lease_s=7200)
    w.clock.advance(60)
    first = store.heartbeat(w.p("l1main"), key, claim["epoch"])
    assert first["lease_until"] == claim["lease_until"]
    w.clock.advance(6600)
    second = store.heartbeat(w.p("l1main"), key, claim["epoch"])
    assert second["lease_until"] == store._iso(w.clock() + 600)
    assert second["lease_until"] > first["lease_until"]
    assert store.verify_integrity() == []


def test_require_seats_is_off_by_default_and_the_daemon_store_follows_the_config(configured_store):
    assert configured_store({}).require_seats is False
    assert configured_store({"require_seats": True}).require_seats is True


@pytest.mark.parametrize("value", ["yes", 1, None, []])
def test_require_seats_must_be_a_boolean(tmp_path, value):
    with pytest.raises(config.ConfigError, match="require_seats must be true or false"):
        config.load_config(write_config(tmp_path, {"require_seats": value}))
