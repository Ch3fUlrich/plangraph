"""Delivery confirmation on the fleet bus: ``ack``, ``status`` and ``unanswered``.

Runs against the real keeper of ``test_fleet_msg.bus`` over loopback HTTP, with the store's
fake clock.  ``messages`` is append-only, so an acknowledgement is a new row addressed to
``bus-ack``; the stored row never changes and ``ack_state`` is derived on read.
"""
from __future__ import annotations

import hashlib
import json
import threading
import time
from dataclasses import replace
from urllib.parse import urlparse

import pytest

from keeper_util import World
from plangraph.fleet_bus import client_endpoints
from plangraph.fleet_bus.client import HttpTransport, Refused, TransportError, build_client, main
from plangraph.keeper import api, auth, store_messages
from plangraph.keeper.errors import Refused as KeeperRefused
from test_fleet_msg import bus  # noqa: F401  (fixture)
from test_keeper_api import make_cfg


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


def _state(client, ref, to="worker"):
    """The verified delivery of a row the sender wrote to *to*."""
    return client.state(str(ref), to=to)["delivery"]


def test_addressee_acknowledges_and_sender_sees_delivered(fleet):
    sender, worker = build_client(fleet.env("router")), build_client(fleet.env("worker"))
    sent = sender.send("worker", "wake up")
    assert _state(sender, sent["msg_id"]) == _state(sender, sent["seq"]) == "unconfirmed"
    assert worker.ack([sent["seq"]]) == [
        {"seq": sent["seq"], "ack_state": "delivered", "delivery": "confirmed", "ack_seq": sent["seq"] + 1}]
    assert _state(sender, sent["msg_id"]) == _state(sender, sent["seq"]) == "confirmed"
    stored = fleet.w.conn.execute("SELECT ack_state FROM messages WHERE seq = ?",
                                  (sent["seq"],)).fetchone()
    assert stored["ack_state"] == "pending"          # the append-only row is untouched


def test_acknowledging_twice_is_harmless(fleet):
    sender, worker = build_client(fleet.env("router")), build_client(fleet.env("worker"))
    seq = sender.send("worker", "once")["seq"]
    first, second = worker.ack([seq]), worker.ack([seq])
    assert first == second
    acks = fleet.w.conn.execute('SELECT COUNT(*) AS n FROM messages WHERE "to" = ?',
                                ("bus-ack",)).fetchone()
    assert acks["n"] == 1


def test_only_the_addressee_may_acknowledge(fleet):
    sender, other = build_client(fleet.env("router")), build_client(fleet.env("a"))
    seq = sender.send("worker", "private")["seq"]
    for impostor in (other, sender):
        with pytest.raises(Refused, match="forbidden"):
            impostor.ack([seq])
    assert _state(sender, seq) == "unconfirmed"
    with pytest.raises(Refused, match="not_found"):
        build_client(fleet.env("worker")).ack([999])


def test_the_host_an_alias_resolves_to_may_acknowledge(fleet):
    fleet.registry.agents["build-l1"] = "worker"        # alias -> host, as the inventory maps it
    seq = _post(fleet, "build-l1")["seq"]
    build_client(fleet.env("worker")).ack([seq])
    assert build_client(fleet.env("router")).state(str(seq), local=True)["delivery"] == "confirmed"


def test_unanswered_lists_old_pending_rows_by_addressee(fleet):
    clock, router = fleet.w.clock, build_client(fleet.env("router"))
    first, second = _post(fleet, "worker")["seq"], _post(fleet, "a")["seq"]
    clock.advance(400)
    third = _post(fleet, "worker")["seq"]
    clock.advance(300)                       # ages: 700, 700, 300 seconds
    late = router.unanswered()               # default threshold: 600 seconds
    assert {to: [row["seq"] for row in rows] for to, rows in late.items()} == {
        "worker": [first], "a": [second]}
    assert {to: [r["seq"] for r in rows] for to, rows in router.unanswered(200).items()} == {
        "worker": [first, third], "a": [second]}
    build_client(fleet.env("worker")).ack([first])
    assert [r["seq"] for r in router.unanswered()["a"]] == [second]
    assert "worker" not in router.unanswered()            # acknowledged rows drop out


def test_send_and_read_are_unchanged_without_an_ack(fleet):
    client = build_client(fleet.env("router"))
    sent = client.send("worker", "plain")
    rows = client.read()
    assert [(r["seq"], r["to"], r["ack_state"]) for r in rows] == [(sent["seq"], "worker", "pending")]
    assert rows[0]["body"] == {"text": "plain"} and "msg_id" in rows[0]
    assert client.unanswered() == {}                      # nothing is old yet


def test_cli_ack_status_and_unanswered(fleet, capsys):
    router, worker = build_client(fleet.env("router")), build_client(fleet.env("worker"))
    sent = router.send("worker", "cli")
    assert main(["status", sent["msg_id"], "--to", "worker"], client=router) == 0
    assert json.loads(capsys.readouterr().out)["row"]["delivery"] == "unconfirmed"
    fleet.w.clock.advance(601)
    assert main(["unanswered"], client=router) == 0
    assert list(json.loads(capsys.readouterr().out)["unanswered"]) == ["worker"]
    assert main(["ack", str(sent["seq"])], client=worker) == 0
    assert json.loads(capsys.readouterr().out)["acked"][0]["ack_state"] == "delivered"
    assert main(["status", str(sent["seq"]), "--to", "worker"], client=router) == 0
    assert json.loads(capsys.readouterr().out)["row"]["delivery"] == "confirmed"
    assert main(["ack", str(sent["seq"])], client=router) == 2      # not the addressee
    assert "refused: forbidden" in capsys.readouterr().err


# ---- fix round 1: reserved namespace, verified projection, pages, per-keeper status ----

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
    assert [r["seq"] for r in build_client(fleet.env("router")).unanswered()["worker"]] == [seq]


def test_a_stored_delivered_state_is_not_a_confirmation(fleet):
    legacy = fleet.w.store.post_message(fleet.w.p("router"), fields={
        "from": "router", "to": "worker", "body": {"text": "claims"}, "ack_state": "delivered"})
    row = fleet.w.store.messages(fleet.w.p("router"), seq=legacy["seq"])[0]
    assert (row["ack_state"], row["delivery"]) == ("delivered", "unconfirmed")
    fleet.w.clock.advance(700)
    late = build_client(fleet.env("router")).unanswered()
    assert [r["seq"] for r in late["worker"]] == [legacy["seq"]]


def test_reads_keep_the_hashed_fields_and_project_delivery_apart(fleet):
    seq = _post(fleet, "worker")["seq"]
    build_client(fleet.env("worker")).ack([seq])
    rows = fleet.fetch_rows()
    assert [(r["seq"], r["to"], r["ack_state"], r.get("delivery")) for r in rows] == [
        (seq, "worker", "pending", "confirmed"), (seq + 1, "bus-ack", "delivered", None)]
    assert all(_hashed(row) == row["hash"] for row in rows)


def test_unanswered_follows_every_page_of_the_backlog(fleet, monkeypatch):
    monkeypatch.setattr(store_messages, "MESSAGES_PAGE", 2)
    old = [_post(fleet, "worker")["seq"] for _ in range(5)]
    late = _post(fleet, "a")["seq"]
    fleet.w.clock.advance(700)
    found = build_client(fleet.env("router")).unanswered()
    assert {to: [r["seq"] for r in rows] for to, rows in found.items()} == {
        "worker": old, "a": [late]}


def test_unanswered_fails_loudly_when_the_cursor_does_not_advance():
    class Stuck:
        def request(self, url, **kwargs):
            return {"rows": [{"seq": 4, "to": "a", "from": "b", "ts": 1}]}
    with pytest.raises(TransportError, match="cursor"):
        client_endpoints.unanswered(Stuck(), "http://keeper", 600)


def test_status_names_its_keeper(fleet):
    client = build_client(fleet.env("router"))
    seq = client.send("worker", "scope")["seq"]
    for bad in ({}, {"to": "worker", "local": True}):
        with pytest.raises(Refused, match="name the keeper"):
            client.state(str(seq), **bad)
    with pytest.raises(Refused, match="ref must be"):
        client.state("not-a-ref", to="worker")
    assert client.state(str(seq), to="a") is None          # that row is not addressed to "a"
    assert client.state(str(seq), to="worker")["seq"] == seq


class Routed:
    """A registry whose agents live on different keepers, as in a real fleet."""

    def __init__(self, endpoints):
        self.endpoints = endpoints

    def resolve(self, identity):
        try:
            return self.endpoints[identity]
        except KeyError:
            raise LookupError(identity) from None


class PerKeeper:
    """One transport per keeper: each keeper issues its own bearer tokens."""

    def __init__(self, by_port):
        self.by_port = by_port

    def request(self, url, **kwargs):
        return self.by_port[urlparse(url).port].request(url, **kwargs)


def test_sender_status_reads_the_addressees_keeper(fleet, tmp_path):
    """Two isolated stores: the row lives on the addressee's keeper, not the sender's."""
    (tmp_path / "keeper-b").mkdir()
    other = World(tmp_path / "keeper-b")
    other.clock.t = time.time()
    srv = api.make_server(other.store, make_cfg(tmp_path / "keeper-b", other), port=0)
    srv.bus_registry = srv.store.bus_registry = fleet.registry
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    try:
        _post(fleet, "a")          # keeper A already holds an unrelated row at sequence 1
        (fleet.root / "token-b-worker.txt").write_text(
            auth.add_principal(other.conn, "worker", "worker", []), encoding="utf-8")
        (fleet.root / "token-b-router.txt").write_text(other.tok("router"), encoding="utf-8")
        a, b = fleet.url, f"http://127.0.0.1:{srv.server_address[1]}"

        def client(host, token_b):
            built = build_client(fleet.env(host))
            b_transport = HttpTransport(replace(built.cfg, token_file=str(fleet.root / token_b)))
            built.registry = Routed({"router": a, "worker": b})
            built.transport = PerKeeper({urlparse(a).port: built.transport,
                                         urlparse(b).port: b_transport})
            return built

        sender = client("router", "token-b-router.txt")
        worker = client("worker", "token-b-worker.txt")
        sent = sender.send("worker", "across keepers")
        assert sent["seq"] == 1                      # also keeper A's local sequence 1
        for ref in (sent["msg_id"], str(sent["seq"])):
            assert sender.state(ref, to="worker")["delivery"] == "unconfirmed"
        assert sender.state(str(sent["seq"]), local=True)["to"] == "a"     # the unrelated row
        assert sender.state(sent["msg_id"], local=True) is None
        worker.ack([sent["seq"]])
        assert sender.state(str(sent["seq"]), to="worker")["delivery"] == "confirmed"
        assert sender.state(sent["msg_id"], to="worker")["to"] == "worker"
    finally:
        srv.shutdown()
        srv.server_close()
        other.close()
