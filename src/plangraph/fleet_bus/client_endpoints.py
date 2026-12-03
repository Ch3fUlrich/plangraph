"""Bind provisioned identities to the endpoints discovery actually probes, and ask a
keeper endpoint for the delivery state of rows."""
import re


class Refused(Exception):
    """A clear, user-facing refusal: nothing was sent, nothing was queued."""


class TransportError(Exception):
    """The peer could not be reached or is unavailable; the spool keeps it."""


#: A row still ``pending`` after this many seconds is unanswered (the alarm's default).
UNANSWERED_S = 600


def ack_rows(transport, endpoint, seqs):
    """Mark rows delivered; the keeper refuses a caller that is not their addressee."""
    return [transport.request(endpoint.rstrip("/") + "/v1/ack_message", method="POST",
                              payload={"seq": seq}) for seq in seqs]


def row_state(transport, endpoint, ref, to=None):
    """The row named by a 32-hex ``msg_id`` or a sequence number on *endpoint*'s keeper.

    A sequence number is scoped to that keeper; with *to*, a row addressed to anyone
    else is not the answer and ``None`` comes back. The row's ``delivery`` is the
    verified projection; its stored ``ack_state`` is returned as hashed.
    """
    query = {"msg_id": ref} if re.fullmatch(r"[0-9a-f]{32}", ref) else {"seq": int(ref)}
    data = transport.request(endpoint.rstrip("/") + "/v1/messages", query=query)
    rows = data.get("rows") if isinstance(data, dict) else None
    row = rows[0] if rows else None
    return row if row is not None and to in (None, row.get("to")) else None


def unanswered(transport, endpoint, older_than_s=UNANSWERED_S):
    """Rows older than *older_than_s* seconds (keeper clock) with no ack row, by addressee.

    Follows the keeper's oldest-first pages by sequence until one comes back empty, so an
    old backlog never hides a later addressee; a cursor that does not advance fails loudly.
    """
    url, by_addressee, since = endpoint.rstrip("/") + "/v1/messages", {}, 0
    while True:
        data = transport.request(url, query={"unanswered_s": int(older_than_s), "since": since})
        rows = data.get("rows") if isinstance(data, dict) else None
        if not isinstance(rows, list):
            raise TransportError("keeper returned no message rows")
        if not rows:
            return by_addressee
        if rows[-1]["seq"] <= since:
            raise TransportError("keeper message cursor did not advance")
        for row in rows:
            by_addressee.setdefault(row["to"], []).append(
                {k: row[k] for k in ("seq", "from", "ts", "msg_id") if k in row})
        since = rows[-1]["seq"]


def peer_endpoints(registry, status):
    """Mirror Registry.refresh, including Self precedence and loopback binding.

    A malformed Self fails closed: a Peer could otherwise pose as the local
    node. Only provisioned identities are included in the health probe map.
    """
    status = status if isinstance(status, dict) else {}
    peers = status.get("Peer", {})
    peers = peers if isinstance(peers, dict) else {}
    lookup = dict(peers)
    local = status.get("Self")
    if "Self" in status and not (isinstance(local, dict)
                                 and isinstance(local.get("PublicKey"), str)
                                 and local["PublicKey"].strip()):
        lookup, local = {}, None
    elif local is not None:
        lookup[local["PublicKey"]] = local
    expected = {}
    for host in registry.hosts.values():
        peer = lookup.get(host.node_id)
        if not isinstance(peer, dict) or peer.get("Online") is not True:
            continue
        name = peer.get("DNSName") or peer.get("HostName")
        if not isinstance(name, str):
            continue
        name = name.rstrip(".")
        if not re.fullmatch(r"[A-Za-z0-9](?:[A-Za-z0-9.-]{0,251}[A-Za-z0-9])?", name):
            continue
        endpoint = (f"http://127.0.0.1:{registry.port}" if peer is local
                    else f"http://{name}:{registry.port}")
        expected.setdefault(endpoint, {})[host.host] = host.key_id
    return expected
