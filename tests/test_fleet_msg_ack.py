"""Delivery confirmation on the fleet bus: ``ack``, ``status`` and ``unanswered``.

Runs against the real keeper of ``test_fleet_msg.bus`` over loopback HTTP, with the store's
fake clock.  ``messages`` is append-only, so an acknowledgement is a new row addressed to
``bus-ack``; the stored row never changes and ``ack_state`` is derived on read.
"""
from __future__ import annotations

import json

import pytest

from plangraph.fleet_bus.client import Refused, build_client, main
from plangraph.keeper import auth
from test_fleet_msg import bus  # noqa: F401  (fixture)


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


def _state(client, ref):
    return client.state(str(ref))["ack_state"]


def test_addressee_acknowledges_and_sender_sees_delivered(fleet):
    sender, worker = build_client(fleet.env("router")), build_client(fleet.env("worker"))
    sent = sender.send("worker", "wake up")
    assert _state(sender, sent["msg_id"]) == _state(sender, sent["seq"]) == "pending"
    assert worker.ack([sent["seq"]]) == [
        {"seq": sent["seq"], "ack_state": "delivered", "ack_seq": sent["seq"] + 1}]
    assert _state(sender, sent["msg_id"]) == _state(sender, sent["seq"]) == "delivered"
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
    assert _state(sender, seq) == "pending"
    with pytest.raises(Refused, match="not_found"):
        build_client(fleet.env("worker")).ack([999])


def test_the_host_an_alias_resolves_to_may_acknowledge(fleet):
    fleet.registry.agents["build-l1"] = "worker"        # alias -> host, as the inventory maps it
    seq = _post(fleet, "build-l1")["seq"]
    build_client(fleet.env("worker")).ack([seq])
    assert _state(build_client(fleet.env("router")), seq) == "delivered"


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
    assert main(["status", sent["msg_id"]], client=router) == 0
    assert json.loads(capsys.readouterr().out)["row"]["ack_state"] == "pending"
    fleet.w.clock.advance(601)
    assert main(["unanswered"], client=router) == 0
    assert list(json.loads(capsys.readouterr().out)["unanswered"]) == ["worker"]
    assert main(["ack", str(sent["seq"])], client=worker) == 0
    assert json.loads(capsys.readouterr().out)["acked"][0]["ack_state"] == "delivered"
    assert main(["status", str(sent["seq"])], client=router) == 0
    assert json.loads(capsys.readouterr().out)["row"]["ack_state"] == "delivered"
    assert main(["ack", str(sent["seq"])], client=router) == 2      # not the addressee
    assert "refused: forbidden" in capsys.readouterr().err
