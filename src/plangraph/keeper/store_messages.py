"""Durable bus rows; notifications are hints, never the source of truth."""
import hashlib
import json
import re
from pathlib import Path

from ..fleet_bus.contract import BODY_MAX, BusError, canonical_post, new_state
from .errors import Refused

_AGENT_TO_RE = re.compile(r'^[A-Za-z0-9](?:[A-Za-z0-9.-]{0,62}[A-Za-z0-9])?$')
#: Recipient of acknowledgement rows. ``messages`` is append-only, so a delivery is a new
#: row ``trace_id = "ack:<seq>"`` that the addressee posts, never an update of the original.
ACK_TO = "bus-ack"
#: Rows one ``messages`` response holds (oldest first); a reader follows ``since`` for the rest.
MESSAGES_PAGE = 1000
_WORKER_HOST_FIELDS = {'host', 'status', 'observed_at', 'down_since',
                       'unknown_run_ids', 'maintenance_until'}


def _worker_host_event(body):
    if not isinstance(body, dict) or 'worker_host' not in body:
        return None
    event = body['worker_host']
    if not isinstance(event, dict) or set(event) != _WORKER_HOST_FIELDS:
        raise Refused("validation", "invalid worker host event")
    host, status = event['host'], event['status']
    observed, since, until = (event[k] for k in ('observed_at', 'down_since', 'maintenance_until'))
    runs = event['unknown_run_ids']
    if (not isinstance(host, str) or not re.fullmatch(r'[a-z][a-z0-9.-]{0,31}', host)
            or status not in ('unreachable', 'maintenance', 'recovered')
            or type(observed) is not int or type(since) is not int
            or not 0 <= since <= observed < 2**63
            or (until is not None and (type(until) is not int or not 0 < until < 2**63))
            or (status == 'unreachable' and until is not None and until > observed)
            or (status == 'maintenance' and (until is None or until <= observed))
            or not isinstance(runs, list)
            or any(not isinstance(run, str) or not re.fullmatch(r'run-[a-zA-Z0-9]{1,64}', run)
                   for run in runs)
            or len(set(runs)) != len(runs)):
        raise Refused("validation", "invalid worker host event")
    return event


#: A row is unanswered while no acknowledgement row exists for it. The stored ``ack_state`` is
#: whatever the poster wrote (legacy), so it never counts as a confirmation.
UNANSWERED = ('m."to" <> ? AND NOT EXISTS ('
              'SELECT 1 FROM messages a WHERE a."to" = ? AND a.trace_id = \'ack:\' || CAST(m.seq AS TEXT))')


class MessagesMixin:
    def post_message(self, principal, registry=None, fields=None, **extra_fields):
        """Commit a hash-linked message before returning its receipt."""
        fields = dict(fields) if fields is not None else dict(extra_fields)
        registry = registry or fields.pop("registry", None) or getattr(self, "bus_registry", None)

        def work(now):
            self._require_role(principal, "router", "l1", "worker", "system")
            allowed = {"from", "to", "body", "trace_id", "key", "run_id",
                       "attempt_n", "ack_state", "ts", "envelope", "msg_id"}
            if set(fields) - allowed:
                raise Refused("validation", "unexpected message fields")
            row = dict(fields)
            for name in ("from", "to", "body"):
                if name not in row:
                    raise Refused("validation", "missing message field")
            if not isinstance(row["to"], str) or not _AGENT_TO_RE.fullmatch(row["to"]):
                raise Refused("validation", "unknown recipient")
            if row["to"] == ACK_TO:
                raise Refused("forbidden", f"{ACK_TO} is written only by ack_message")
            for name in ("from", "to", "trace_id", "key", "run_id"):
                row.setdefault(name, "")
                if not isinstance(row[name], str):
                    raise Refused("validation", "message identifier must be text")
            row.setdefault("attempt_n", 0)
            row.setdefault("ts", int(now * 1000))
            row.setdefault("ack_state", "pending")
            for name in ("attempt_n", "ts"):
                if type(row[name]) is not int or not 0 <= row[name] <= 2**63 - 1:
                    raise Refused("validation", "invalid message integer")
            if row["ack_state"] not in {"pending", "delivered", "failed"}:
                raise Refused("validation", "invalid delivery state")
            try:
                body_str = json.dumps(row["body"], allow_nan=False)
            except (ValueError, TypeError):
                raise Refused("validation", "message body must be JSON serializable") from None
            if len(body_str.encode("utf-8")) > BODY_MAX:
                raise Refused("too_large", f"message body exceeds {BODY_MAX} bytes")

            envelope = fields.get("envelope")
            msg_id = fields.get("msg_id")
            host_event = _worker_host_event(row["body"])
            if host_event is not None:
                self._require_role(principal, "router", "system")
                if not msg_id or envelope is not None:
                    raise Refused("validation", "worker host event needs an unsigned message ID")
                if (host_event["status"] == "maintenance" or
                        (host_event["maintenance_until"] or 0) > host_event["observed_at"]):
                    if row["to"] != "host-health":
                        raise Refused("validation", "maintenance events use the host health recipient")

            if msg_id is not None:
                if not isinstance(msg_id, str):
                    raise Refused("bad_request", "msg_id must be a string")

            if envelope is not None:
                if not isinstance(envelope, dict):
                    raise Refused("bad_request", "envelope must be a JSON object")
                for req in ("host", "sig", "nonce", "ts", "msg_id"):
                    if req not in envelope:
                        raise Refused("bad_request", f"envelope missing field {req!r}")
                    if req in ("host", "sig", "nonce", "msg_id") and not isinstance(envelope[req], str):
                        raise Refused("bad_request", f"invalid type for envelope field {req!r}")
                    if req == "ts" and not isinstance(envelope[req], (int, float, str)):
                        raise Refused("bad_request", f"invalid type for envelope field {req!r}")
                if msg_id and msg_id != envelope["msg_id"]:
                    raise Refused("bad_request", "envelope msg_id mismatch")
                msg_id = str(envelope["msg_id"])

                # G1-1: Signed envelope requires body == {"text": <str>} and verifies against that str.
                if not isinstance(row["body"], dict) or list(row["body"].keys()) != ["text"] or not isinstance(row["body"]["text"], str):
                    raise Refused("validation", "signed envelope requires body {'text': <str>}")

                # V2-3: 'from' must equal signed host
                if row["from"] != envelope["host"]:
                    raise Refused("forbidden", "from does not match signed host")

                if registry is None:
                    raise Refused("unknown_kid", f"no registry configured for host {envelope['host']!r}")
                host = registry.hosts.get(envelope["host"])
                if host is None:
                    raise Refused("unknown_kid", f"unknown host {envelope['host']!r}")

                # V2-7: refuse an envelope whose kid differs from host key id; do not take it from envelope
                if "kid" in envelope and envelope["kid"] is not None and envelope["kid"] != host.key_id:
                    raise Refused("unknown_kid", "envelope kid does not match host key id")

                wire = {
                    "from": envelope["host"],
                    "to": row["to"],
                    "ts": envelope["ts"],
                    "nonce": envelope["nonce"],
                    "msg_id": envelope["msg_id"],
                    "kid": host.key_id,
                    "text": row["body"]["text"],
                }
                if row.get("attempt_n"):
                    wire["attempt_n"] = row["attempt_n"]
                wire_bytes = json.dumps(wire).encode("utf-8")

                bus_state = getattr(self, "bus_state", None)
                if bus_state is None:
                    bus_state = self.bus_state = new_state()
                try:
                    registry.validate_post(envelope["host"], wire_bytes, envelope["sig"], now, bus_state)
                except BusError as exc:
                    raise Refused(exc.code, str(exc)) from exc
            else:
                # G1-6: Unsigned post: router/system may set 'from' only to their own name or a registered host
                if principal.role in ("router", "system"):
                    is_self = (row["from"] == principal.name)
                    is_host = bool(registry and row["from"] in registry.hosts)
                    is_relay = (row["from"] == "relay")
                    if not (is_self or is_host or is_relay):
                        raise Refused("forbidden", "from must be own name or a registered host")
                else:
                    if row["from"] != principal.name:
                        raise Refused("forbidden", "from does not match Bearer principal")

            # Envelope cryptographic validation is deliberately performed before acquiring self._write()
            # so that CPU-bound HMAC verification does not hold the database write lock.
            # Nonce uniqueness, idempotency, and row insertion are then executed atomically inside the write lock.
            is_conflict = False
            with self._write():
                if envelope is not None:
                    seen = self.conn.execute("SELECT nonce FROM message_nonces WHERE nonce = ?", (envelope["nonce"],)).fetchone()
                    if seen:
                        raise Refused("replayed_nonce", "nonce already seen")

                body_hash = None
                if msg_id:
                    content_obj = {
                        "from": row["from"],
                        "to": row["to"],
                        "body": row["body"],
                    }
                    for extra in ("trace_id", "key", "run_id", "attempt_n"):
                        if extra in row and row[extra]:
                            content_obj[extra] = row[extra]
                    body_hash = hashlib.sha256(json.dumps(content_obj, sort_keys=True, separators=(",", ":")).encode("utf-8")).hexdigest()

                    existing = self.conn.execute("SELECT seq, body_hash FROM message_envelopes WHERE msg_id = ?", (msg_id,)).fetchone()
                    if existing:
                        if existing["body_hash"] == body_hash:
                            # V2-4: record nonce on idempotent retry path too
                            if envelope is not None:
                                self.conn.execute(
                                    'INSERT INTO message_nonces (nonce, host, ts) VALUES (?, ?, ?)',
                                    (envelope["nonce"], envelope["host"], int(now * 1000)),
                                )
                            msg_row = self.conn.execute("SELECT * FROM messages WHERE seq = ?", (existing["seq"],)).fetchone()
                            ret = dict(msg_row)
                            ret["body"] = json.loads(ret["body"])
                            ret["msg_id"] = msg_id
                            return ret
                        # V2-4: record nonce on conflict path too before raising
                        if envelope is not None:
                            self.conn.execute(
                                'INSERT INTO message_nonces (nonce, host, ts) VALUES (?, ?, ?)',
                                (envelope["nonce"], envelope["host"], int(now * 1000)),
                            )
                        is_conflict = True

                if not is_conflict:
                    msg_fields = {k: v for k, v in row.items() if k not in ("envelope", "msg_id")}
                    msg_fields["posted_by"] = principal.name
                    inserted = self._insert_message(**msg_fields)

                    if msg_id:
                        host_name = envelope["host"] if envelope else row["from"]
                        self.conn.execute(
                            'INSERT INTO message_envelopes (msg_id, seq, body_hash, host, ts) VALUES (?, ?, ?, ?, ?)',
                            (msg_id, inserted["seq"], body_hash, host_name, int(now * 1000)),
                        )
                        inserted["msg_id"] = msg_id

                    if envelope is not None:
                        self.conn.execute(
                            'INSERT INTO message_nonces (nonce, host, ts) VALUES (?, ?, ?)',
                            (envelope["nonce"], envelope["host"], int(now * 1000)),
                        )

                    if host_event is not None:
                        self._project_worker_host_event(host_event, now)
                    self._write_outbox_metadata(inserted)

            if is_conflict:
                raise Refused("conflict", "msg_id reused with different content")

            return inserted

        return self._run(principal, "post_message", fields.get("key"), work)

    def ack_message(self, principal, registry=None, fields=None):
        """Mark a row delivered; only its addressee (principal or host) may.

        Acknowledging twice returns the first acknowledgement and appends nothing.
        """
        registry = registry or getattr(self, "bus_registry", None)
        fields = fields or {}

        def work(now):
            self._require_role(principal, "router", "l1", "worker", "system")
            seq = fields.get("seq")
            if set(fields) != {"seq"} or type(seq) is not int:
                raise Refused("validation", "ack needs exactly an integer seq")
            with self._write():
                row = self.conn.execute('SELECT "to" FROM messages WHERE seq = ?', (seq,)).fetchone()
                if row is None or row["to"] == ACK_TO:
                    raise Refused("not_found", f"no message {seq}")
                host = registry.agents.get(row["to"]) if registry is not None else None
                if principal.name not in (row["to"], host):
                    raise Refused("forbidden", "only the addressee may acknowledge a message")
                done = self.conn.execute('SELECT seq FROM messages WHERE "to" = ? AND trace_id = ?',
                                         (ACK_TO, f"ack:{seq}")).fetchone()
                if done is None:
                    done = self._insert_message(**{
                        "from": principal.name, "to": ACK_TO, "trace_id": f"ack:{seq}", "key": "",
                        "run_id": "", "attempt_n": 0, "ts": int(now * 1000), "ack_state": "delivered",
                        "posted_by": principal.name, "body": {"ack": seq}})
            return {"seq": seq, "ack_state": "delivered", "delivery": "confirmed", "ack_seq": done["seq"]}

        return self._run(principal, "ack_message", None, work)

    def _project_worker_host_event(self, event, now):
        """Update the paged finding in the same transaction as the bus receipt."""
        from .store_support import iso

        code = "worker_host_unreachable:" + event["host"]
        prior = self._alert_row("finding", None, code)
        if prior is not None:
            previous = json.loads(prior["msg"])
            if previous["observed_at"] > event["observed_at"]:
                return
        payload = json.dumps(event, sort_keys=True)
        if event["status"] == "unreachable":
            self._alerts_raise_finding(None, code, payload, now)
        elif prior is None:
            self.conn.execute(
                "INSERT INTO alerts(kind,code,msg,first_seen,last_seen,state)"
                " VALUES('finding',?,?,?,?,'resolved')", (code, payload, iso(now), iso(now)))
        else:
            self.conn.execute(
                "UPDATE alerts SET state='resolved', msg=?, last_seen=? WHERE id=?",
                (payload, iso(now), prior["id"]))
            if prior["state"] == "open":
                self._alert_telemetry("alert_cleared", None, code, now)

    def _write_outbox_metadata(self, inserted):
        try:
            outbox_dir = getattr(self, "outbox_dir", None)
            if not outbox_dir:
                p = getattr(self, "path", None) or getattr(self.conn, "path", None)
                if p:
                    outbox_dir = Path(p).parent
            if outbox_dir:
                outbox_path = Path(outbox_dir) / "outbox.jsonl"
                meta = {k: v for k, v in inserted.items() if k != "body"}
                with open(outbox_path, "a", encoding="utf-8") as f:
                    f.write(json.dumps(meta, sort_keys=True) + "\n")
        except Exception:
            pass

    def _insert_message(self, **row):
        last = self.conn.execute('SELECT seq,hash FROM messages ORDER BY seq DESC LIMIT 1').fetchone()
        row["seq"] = last["seq"] + 1 if last else 1
        row["prev_hash"] = last["hash"] if last else "0" * 64
        payload = json.dumps(row, sort_keys=True, separators=(",", ":"), ensure_ascii=True)
        row["hash"] = hashlib.sha256((row["prev_hash"] + payload).encode()).hexdigest()
        names = list(row)
        columns = ",".join('"' + n + '"' for n in names)
        values = [json.dumps(row[n], allow_nan=False) if n == "body" else row[n] for n in names]
        self.conn.execute(f'INSERT INTO messages ({columns}) VALUES ({",".join("?" for _ in names)})', values)
        return row

    def _project_delivery(self, rows):
        """Add ``delivery`` (``confirmed`` or ``unconfirmed``) beside the stored fields.

        ``confirmed`` means the addressee appended an ack row (only ``ack_message`` writes
        ``bus-ack``). The stored fields, ``ack_state`` among them, are returned as hashed.
        """
        rows = [row for row in rows if row["to"] != ACK_TO]
        for row in rows:
            row["delivery"] = "unconfirmed"
        for start in range(0, len(rows), 500):
            chunk = rows[start:start + 500]
            marks = ",".join("?" for _ in chunk)
            done = {r["trace_id"] for r in self.conn.execute(
                f'SELECT trace_id FROM messages WHERE "to" = ? AND trace_id IN ({marks})',
                [ACK_TO, *(f"ack:{row['seq']}" for row in chunk)]).fetchall()}
            for row in chunk:
                if f"ack:{row['seq']}" in done:
                    row["delivery"] = "confirmed"

    def messages(self, principal, **filters):
        """Read ordered rows using parameterized cursor and linkage filters."""
        def work(now):
            allowed = {"trace_id", "key", "run_id", "ts_min", "ts_max", "since", "msg_id", "seq", "unanswered_s"}
            if set(filters) - allowed:
                raise Refused("validation", "unknown message filter")
            clauses, params = [], []
            for name, value in filters.items():
                if name == "msg_id":
                    clauses.append('e.msg_id = ?')
                    params.append(value)
                    continue
                column, op = {"ts_min": ("ts", ">="), "ts_max": ("ts", "<="),
                              "since": ("seq", ">"), "unanswered_s": ("ts", "<=")}.get(name, (name, "="))
                if name in {"ts_min", "ts_max", "since", "seq", "unanswered_s"}:
                    try:
                        value = int(value)
                    except (TypeError, ValueError):
                        raise Refused("validation", "invalid message cursor") from None
                    if value < 0 or value > 2**63 - 1:
                        raise Refused("validation", "invalid message cursor")
                if name == "unanswered_s":
                    # Rows older than *value* seconds that no ack row answers.
                    clauses.append(UNANSWERED)
                    params += [ACK_TO, ACK_TO]
                    value = int(now * 1000) - value * 1000
                clauses.append(f'm."{column}" {op} ?')
                params.append(value)
            sql = """
                SELECT m.*, e.msg_id
                FROM messages m
                LEFT JOIN message_envelopes e ON m.seq = e.seq
            """ + (" WHERE " + " AND ".join(clauses) if clauses else "")
            rows = []
            for record in self.conn.execute(sql + f" ORDER BY m.seq LIMIT {MESSAGES_PAGE}", params).fetchall():
                row = dict(record)
                row["body"] = json.loads(row["body"])
                if row.get("msg_id") is None:
                    row.pop("msg_id", None)
                rows.append(row)
            self._project_delivery(rows)
            return rows

        audit_key = filters.get("key") if isinstance(filters.get("key"), str) else None
        return self._run(principal, "messages", audit_key, work)
