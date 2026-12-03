"""Keeper delivery confirmation over the bus HTTP API and through fleet-msg.

Runs against the real keeper of ``test_fleet_msg.bus`` over loopback HTTP, with the store's
fake clock.  ``messages`` is append-only, so an acknowledgement is a new row addressed to
``bus-ack``; ``delivery`` is derived without changing the stored row.
"""
from __future__ import annotations

import hashlib
import json
import os
import subprocess
import sys
import threading
import urllib.request
from contextlib import closing
from dataclasses import replace
from pathlib import Path

import pytest

from keeper_util import World
from merge_batch_env import train_cli  # noqa: F401  (fixture)
from plangraph.fleet_bus.client import HttpTransport, Refused, build_client, load_config
from plangraph.fleet_bus.contract import SKEW_S
from plangraph.keeper import api, auth, db, store_messages
from plangraph.keeper.errors import Refused as KeeperRefused
from plangraph.keeper.store import Store
from test_fleet_msg import bus  # noqa: F401  (fixture)
from test_keeper_api import make_cfg

PG_DSN = os.environ.get("PG_DSN")


@pytest.fixture()
def fleet(bus):  # noqa: F811
    """``worker`` and ``a`` get their own principals, so each acts as itself."""
    for name, role in (("worker", "worker"), ("a", "l1")):
        token = auth.add_principal(bus.w.conn, name, role, [])
        (bus.root / f"token-{name}.txt").write_text(token, encoding="utf-8")
    return bus


def _post(fleet, to, text="hi"):
    """An unsigned row from the router at the fake clock's time."""
    return fleet.w.store.post_message(
        fleet.w.p("router"), fields={"from": "router", "to": to, "body": {"text": text}})


def _sender(fleet):
    client = build_client(fleet.env("router"))
    # Signed sends must use the same clock as the keeper's skew check.
    client.clock = fleet.w.clock
    return client


def _request(fleet, who, path, **kwargs):
    transport = HttpTransport(load_config(fleet.env(who)))
    return transport.request(f"{fleet.url}/v1/{path}", **kwargs)


def _ack(fleet, who, seq):
    return _request(fleet, who, "ack_message", method="POST", payload={"seq": seq})


def _messages(fleet, **query):
    return _request(fleet, "router", "messages", query=query)["rows"]


def _state(fleet, ref):
    query = {"seq": ref} if isinstance(ref, int) else {"msg_id": ref}
    return _messages(fleet, **query)[0]["delivery"]


@pytest.mark.parametrize("direct,staged,expected", [
    ("direct-cli", "staged-cli", "direct-cli"),
    (None, "staged-cli", "staged-cli"),
    (None, None, None),
])
def test_receipt_cli_selection(direct, staged, expected, monkeypatch):
    for name, value in (("PLANGRAPH_BIN", direct), ("PLANGRAPH_TEST_CLI", staged)):
        if value is None:
            monkeypatch.delenv(name, raising=False)
        else:
            monkeypatch.setenv(name, value)
    assert _receipt_cli() == expected


def test_addressee_acknowledges_and_sender_sees_delivered(fleet):
    sender = _sender(fleet)
    sent = sender.send("worker", "wake up")
    assert _state(fleet, sent["msg_id"]) == _state(fleet, sent["seq"]) == "unconfirmed"
    assert _ack(fleet, "worker", sent["seq"]) == {
        "seq": sent["seq"], "ack_state": "delivered", "delivery": "confirmed",
        "ack_seq": sent["seq"] + 1}
    assert _state(fleet, sent["msg_id"]) == _state(fleet, sent["seq"]) == "confirmed"
    stored = fleet.w.conn.execute("SELECT ack_state FROM messages WHERE seq = ?",
                                  (sent["seq"],)).fetchone()
    assert stored["ack_state"] == "pending"          # the append-only row is untouched


def test_acknowledging_twice_is_harmless(fleet):
    sender = _sender(fleet)
    seq = sender.send("worker", "once")["seq"]
    first, second = _ack(fleet, "worker", seq), _ack(fleet, "worker", seq)
    assert first == second
    acks = fleet.w.conn.execute('SELECT COUNT(*) AS n FROM messages WHERE "to" = ?',
                                ("bus-ack",)).fetchone()
    assert acks["n"] == 1


def test_only_the_addressee_may_acknowledge(fleet):
    sender = _sender(fleet)
    seq = sender.send("worker", "private")["seq"]
    for impostor in ("a", "router"):
        with pytest.raises(Refused, match="forbidden"):
            _ack(fleet, impostor, seq)
    assert _state(fleet, seq) == "unconfirmed"
    with pytest.raises(Refused, match="not_found"):
        _ack(fleet, "worker", 999)


def test_the_host_an_alias_resolves_to_may_acknowledge(fleet):
    fleet.registry.agents["build-l1"] = "worker"        # alias -> host, as the inventory maps it
    seq = _post(fleet, "build-l1")["seq"]
    _ack(fleet, "worker", seq)
    assert _state(fleet, seq) == "confirmed"


def test_unanswered_lists_old_pending_rows_by_addressee(fleet):
    clock = fleet.w.clock
    first, second = _post(fleet, "worker")["seq"], _post(fleet, "a")["seq"]
    clock.advance(400)
    third = _post(fleet, "worker")["seq"]
    clock.advance(300)                       # ages: 700, 700, 300 seconds
    assert [row["seq"] for row in _messages(fleet, unanswered_s=600)] == [first, second]
    assert [row["seq"] for row in _messages(fleet, unanswered_s=200)] == [first, second, third]
    _ack(fleet, "worker", first)
    assert [row["seq"] for row in _messages(fleet, unanswered_s=600)] == [second]


def test_send_and_read_are_unchanged_without_an_ack(fleet):
    client = _sender(fleet)
    sent = client.send("worker", "plain")
    rows = client.read()
    assert [(r["seq"], r["to"], r["ack_state"]) for r in rows] == [(sent["seq"], "worker", "pending")]
    assert rows[0]["body"] == {"text": "plain"} and "msg_id" in rows[0]
    assert _messages(fleet, unanswered_s=600) == []                      # nothing is old yet


def _receipt_cli():
    return os.environ.get("PLANGRAPH_BIN") or os.environ.get("PLANGRAPH_TEST_CLI")


def test_cli_ack_status_and_unanswered(fleet, monkeypatch, request):
    binary = _receipt_cli() or str(request.getfixturevalue("train_cli"))
    shim = Path(__file__).resolve().parents[1] / "tools" / "fleet-msg"
    monkeypatch.setattr(store_messages, "MESSAGES_PAGE", 1)

    def run(who, *args, code=0):
        env = {**os.environ, **fleet.env(who), "PLANGRAPH_BIN": binary}
        command = [str(shim)] if os.name != "nt" else [binary, "fleet-msg"]
        result = subprocess.run([*command, *args], env=env, text=True, capture_output=True, timeout=20)
        assert result.returncode == code, result.stderr
        return json.loads(result.stdout) if code == 0 else result.stderr

    fleet.w.clock.advance(-2 * SKEW_S)  # Model a fixture that waited for the CLI build.
    sent = _sender(fleet).send("worker", "cli")
    assert not sent["queued"], sent
    later = _post(fleet, "a")
    assert run("router", "status", sent["msg_id"], "--to", "worker")["row"]["delivery"] == "unconfirmed"
    fleet.w.clock.advance(601)
    assert {to: [row["seq"] for row in rows]
            for to, rows in run("router", "unanswered")["unanswered"].items()} == {
        "worker": [sent["seq"]], "a": [later["seq"]]}
    assert run("worker", "ack", str(sent["seq"]))["acked"][0]["ack_state"] == "delivered"
    assert run("router", "status", str(sent["seq"]), "--to", "worker")["row"]["delivery"] == "confirmed"
    assert run("router", "status", str(sent["seq"]), "--local")["row"]["delivery"] == "confirmed"
    assert run("router", "status", str(sent["seq"]), "--to", "a") == {"row": None}
    assert "refused: forbidden" in run("router", "ack", str(sent["seq"]), code=2)
    assert list(run("router", "unanswered")["unanswered"]) == ["a"]


def _hashed(row):
    """Recompute a row's hash from the fields ``_insert_message`` hashes."""
    kept = {k: v for k, v in row.items() if k not in {"hash", "msg_id", "delivery"}}
    payload = json.dumps(kept, sort_keys=True, separators=(",", ":"), ensure_ascii=True)
    return hashlib.sha256((row["prev_hash"] + payload).encode()).hexdigest()


def test_ordinary_posts_cannot_write_the_ack_namespace(fleet):
    seq = _post(fleet, "worker")["seq"]
    for name in ("router", "system"):
        forged = {"from": name, "to": "bus-ack", "trace_id": f"ack:{seq}",
                  "body": {"ack": seq}, "ack_state": "delivered"}
        with pytest.raises(KeeperRefused, match="ack_message"):
            fleet.w.store.post_message(fleet.w.p(name), fields=forged)
    row = fleet.w.store.messages(fleet.w.p("router"), seq=seq)[0]
    assert row["delivery"] == "unconfirmed"
    fleet.w.clock.advance(700)
    assert [r["seq"] for r in _messages(fleet, unanswered_s=600)] == [seq]


def test_a_stored_delivered_state_is_not_a_confirmation(fleet):
    legacy = fleet.w.store.post_message(fleet.w.p("router"), fields={
        "from": "router", "to": "worker", "body": {"text": "claims"}, "ack_state": "delivered"})
    row = fleet.w.store.messages(fleet.w.p("router"), seq=legacy["seq"])[0]
    assert (row["ack_state"], row["delivery"]) == ("delivered", "unconfirmed")
    fleet.w.clock.advance(700)
    assert [r["seq"] for r in _messages(fleet, unanswered_s=600)] == [legacy["seq"]]


def _seed_ambiguous_ack(world):
    store, router, worker = world.store, world.p("router"), world.p("workerA")
    message = store.post_message(router, fields={
        "from": "router", "to": worker.name, "body": {"text": "hi"}})
    seq = message["seq"]
    # A pre-upgrade ordinary post could have exactly the same fields and valid hash.
    with store._write():
        legacy = store._insert_message(**{
            "from": worker.name, "to": "bus-ack", "trace_id": f"ack:{seq}", "key": "",
            "run_id": "", "attempt_n": 0, "ts": int(world.clock() * 1000),
            "ack_state": "delivered", "posted_by": worker.name, "body": {"ack": seq}})
    world.clock.advance(700)
    return message, legacy


def _assert_ambiguous_ack_requires_receipt(store, world, message, legacy):
    router = auth.authenticate(store.conn, world.tok("router"))
    worker = auth.authenticate(store.conn, world.tok("workerA"))
    seq = message["seq"]
    assert store.messages(router, since=0) == [
        {**row, "delivery": "unconfirmed"} for row in (message, legacy)]
    assert [row["seq"] for row in store.messages(router, unanswered_s=600)] == [seq]
    assert store.conn.execute("SELECT COUNT(*) FROM message_acks").fetchone()[0] == 0

    receipt = store.ack_message(worker, fields={"seq": seq})
    assert receipt["ack_seq"] == legacy["seq"] + 1
    assert store.ack_message(worker, fields={"seq": seq}) == receipt
    confirmed = store.messages(router, seq=seq)[0]
    assert confirmed == {**message, "delivery": "confirmed"}
    assert _hashed(confirmed) == message["hash"]
    assert store.messages(router, unanswered_s=600) == []
    preserved = store.messages(router, seq=legacy["seq"])[0]
    assert preserved == {**legacy, "delivery": "unconfirmed"}
    assert _hashed(preserved) == legacy["hash"]


def test_ambiguous_ack_row_requires_a_new_server_receipt(tmp_path):
    world = World(tmp_path)
    try:
        _assert_ambiguous_ack_requires_receipt(world.store, world, *_seed_ambiguous_ack(world))
    finally:
        world.close()


def test_sqlite_upgrade_preserves_ambiguous_rows(tmp_path, monkeypatch):
    with monkeypatch.context() as prior:
        old_schema = "\n".join(stmt for stmt in db._split_statements(db.SCHEMA, disallow=())
                               if "message_acks" not in stmt)
        prior.setattr(db, "SCHEMA", old_schema)
        world = World(tmp_path, backend="sqlite")
    try:
        assert world.conn.execute(
            "SELECT name FROM sqlite_master WHERE name = 'message_acks'").fetchone() is None
        historical = _seed_ambiguous_ack(world)
    finally:
        world.close()
    with closing(db.open_db(world.path, backend="sqlite")) as conn:
        _assert_ambiguous_ack_requires_receipt(Store(conn, clock=world.clock), world, *historical)


@pytest.mark.skipif(not PG_DSN, reason="PG_DSN not set (Postgres service container)")
def test_pg_upgrade_preserves_ambiguous_rows(tmp_path, monkeypatch):
    import psycopg

    from plangraph.keeper import db_pg, schema_pg

    path = tmp_path / "keeper.db"
    namespace = db_pg.derive_schema(path)
    with psycopg.connect(PG_DSN, autocommit=True) as raw:
        try:
            with monkeypatch.context() as prior:
                prior.setenv("PG_SCHEMA", namespace)
                prior.setattr(schema_pg, "MIGRATIONS", tuple(
                    step for step in schema_pg.MIGRATIONS if step.version <= 28))
                world = World(tmp_path, backend="postgres", dsn=PG_DSN)
            try:
                assert world.conn.execute("SELECT MAX(version) FROM schema_migrations").fetchone()[0] == 28
                assert world.conn.execute("SELECT to_regclass('message_acks')").fetchone()[0] is None
                historical = _seed_ambiguous_ack(world)
            finally:
                world.close()
            applied = db_pg.migrate(raw, namespace)
            with closing(db.open_db(path, backend="postgres", dsn=PG_DSN, schema=namespace)) as conn:
                _assert_ambiguous_ack_requires_receipt(Store(conn, clock=world.clock), world, *historical)
            assert applied == list(range(29, schema_pg.LATEST + 1))
            assert db_pg.migrate(raw, namespace) == []
        finally:
            raw.execute(f'DROP SCHEMA IF EXISTS "{namespace}" CASCADE')


def test_reads_keep_the_hashed_fields_and_project_delivery_apart(fleet):
    seq = _post(fleet, "worker")["seq"]
    _ack(fleet, "worker", seq)
    rows = fleet.fetch_rows()
    assert [(r["seq"], r["to"], r["ack_state"], r.get("delivery")) for r in rows] == [
        (seq, "worker", "pending", "confirmed"), (seq + 1, "bus-ack", "delivered", "unconfirmed")]
    assert all(_hashed(row) == row["hash"] for row in rows)


def test_keeper_filters_each_page_of_the_unanswered_backlog(fleet, monkeypatch):
    monkeypatch.setattr(store_messages, "MESSAGES_PAGE", 2)
    old = [_post(fleet, "worker")["seq"] for _ in range(5)]
    late = _post(fleet, "a")["seq"]
    fleet.w.clock.advance(700)
    _ack(fleet, "worker", old[2])
    since, found = 0, []
    for _ in range(4):
        page = _messages(fleet, unanswered_s=600, since=since)
        if not page:
            break
        found.extend(row["seq"] for row in page)
        since = page[-1]["seq"]
    assert found == [old[0], old[1], old[3], old[4], late]


class Routed:
    """A registry whose agents live on different keepers, as in a real fleet."""

    def __init__(self, endpoints):
        self.endpoints = endpoints

    def resolve(self, identity):
        try:
            return self.endpoints[identity]
        except KeyError:
            raise LookupError(identity) from None


def test_sender_status_reads_the_addressees_keeper(fleet, tmp_path):
    """Two isolated stores: the row lives on the addressee's keeper, not the sender's."""
    (tmp_path / "keeper-b").mkdir()
    other = World(tmp_path / "keeper-b")
    other.clock.t = fleet.w.clock()
    native = _receipt_cli() if sys.platform.startswith("linux") else None
    fixture_host = "127.0.0.2" if native else "127.0.0.1"
    port = fleet.registry.port if native else 0
    srv = api.make_server(other.store, make_cfg(tmp_path / "keeper-b", other),
                          host=fixture_host, port=port)
    srv.bus_registry = srv.store.bus_registry = fleet.registry
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    try:
        _post(fleet, "a")          # keeper A already holds an unrelated row at sequence 1
        (fleet.root / "token-b-worker.txt").write_text(
            auth.add_principal(other.conn, "worker", "worker", []), encoding="utf-8")
        (fleet.root / "token-b-router.txt").write_text(other.tok("router"), encoding="utf-8")
        a, b = fleet.url, f"http://{fixture_host}:{srv.server_address[1]}"

        sender = _sender(fleet)
        sender.registry = Routed({"router": a, "worker": b})
        direct = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        sender.transport = HttpTransport(
            replace(sender.cfg, token_file=str(fleet.root / "token-b-router.txt")), opener=direct)
        worker = HttpTransport(
            replace(sender.cfg, token_file=str(fleet.root / "token-b-worker.txt")), opener=direct)
        sent = sender.send("worker", "across keepers")
        assert sent["seq"] == 1                      # also keeper A's local sequence 1
        for query in ({"msg_id": sent["msg_id"]}, {"seq": sent["seq"]}):
            assert sender.transport.request(f"{b}/v1/messages", query=query)["rows"][0]["delivery"] == "unconfirmed"
        assert _messages(fleet, seq=sent["seq"])[0]["to"] == "a"
        assert _messages(fleet, msg_id=sent["msg_id"]) == []
        if native:
            snapshot = fleet.root / "split-status.json"
            snapshot.write_text(json.dumps({
                "Self": {"PublicKey": "node-router", "Online": True, "DNSName": "fixture"},
                "Peer": {"node-worker": {"Online": True, "DNSName": fixture_host}},
            }), encoding="utf-8")

            def status(*args, split_token="token-router.txt"):
                env = {**os.environ, **fleet.env("router"),
                       "FLEET_MSG_STATUS_FILE": str(snapshot),
                       "PG_TOKEN_FILE": str(fleet.root / split_token)}
                result = subprocess.run([native, "fleet-msg", "status", *args], env=env,
                                        text=True, capture_output=True, timeout=20, check=True)
                return json.loads(result.stdout)["row"]

            assert status("1", "--local")["to"] == "a"
            assert status("1", "--to", "worker", split_token="token-b-router.txt")["delivery"] == "unconfirmed"
        worker.request(f"{b}/v1/ack_message", method="POST", payload={"seq": sent["seq"]})
        for query in ({"msg_id": sent["msg_id"]}, {"seq": sent["seq"]}):
            row = sender.transport.request(f"{b}/v1/messages", query=query)["rows"][0]
            assert (row["to"], row["delivery"]) == ("worker", "confirmed")
        if native:
            for ref in ("1", sent["msg_id"]):
                assert status(ref, "--to", "worker", split_token="token-b-router.txt")["delivery"] == "confirmed"
    finally:
        srv.shutdown()
        srv.server_close()
        other.close()
