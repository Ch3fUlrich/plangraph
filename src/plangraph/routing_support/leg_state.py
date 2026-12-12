"""Provider-response evidence, scoped to a serving leg/account/combo.

Writers are transport adapters, never prompt parsers. No CLI or MCP writer is
provided. Probe passes must be called only after an actual provider success.
"""
from __future__ import annotations

import math
import os
from pathlib import Path
import re
import sqlite3
import time
from datetime import datetime
from email.utils import parsedate_to_datetime

from plangraph.routing_errors import CREDIT_AUTH_MARKER, busy_refusal

REPROBE_MINUTES = 10

#: D-3685/D-6082: cap flat fallback down_s at 24 h; provider-stated resets are uncapped.
RESET_CAP_S = 86400
#: Failure evidence (non-provider-reset) expires after six hours.
EVIDENCE_TTL_S = 6 * 60 * 60

#: Probe/harness evidence is leg-level; provider responses keep exact-tuple scope
#: (omitted account/combo dimensions are not wildcards for provider responses).
_SCOPE = "((account IS ? AND combo IS ?) OR (account IS NULL AND combo IS NULL AND source != 'provider-response'))"

_AGY_GEMINI_POOL = ("gemini-4-hydrogen", "gemini-4-argon")
_AGY_QUOTA_MODELS = (*_AGY_GEMINI_POOL, "gemini-4-neon", "claude-sonnet-5-5", "claude-opus-5-5")
_AGY_EFFORTS = ("low", "medium", "high", "xhigh", "max")
_AGY_QUOTA_KEY = re.compile(r"agy[/:](" + "|".join(_AGY_QUOTA_MODELS)
                           + r")(?:-(?:" + "|".join(_AGY_EFFORTS) + r"))?")
_LIMIT_SOURCES = ("harness-stderr", "provider-response")
#: The callers of the liveness and review probes (spawner/leg_probe.py): their pass never clears a limit.
PROBE_CALLERS = ("leg-probe", "review-probe")


def leg_key(leg):
    """One leg key for probe and quota bookkeeping (Q16/M8).
    Prefix only bare agy models; provider-qualified models are their own keys.
    Legacy rows without a harness keep their historical model-only keys.
    """
    return ('agy/' + leg.model if getattr(leg, 'harness', None) == 'agy' and '/' not in leg.model
            else leg.model)


def agy_model_key(leg):
    """Normalize effort aliases for model-specific Antigravity probe evidence."""
    match = _AGY_QUOTA_KEY.fullmatch(leg) if isinstance(leg, str) else None
    return "agy:" + match[1] if match else leg


def quota_key(leg):
    """Normalize Antigravity quota keys, including the shared Argon/Hydrogen pool."""
    model = agy_model_key(leg)
    return "agy:" + _AGY_GEMINI_POOL[0] if model == "agy:" + _AGY_GEMINI_POOL[1] else model


def _event_keys(leg, agy, *, pooled=True):
    if not agy:
        return (leg,)
    model = leg[4:]
    models = _AGY_GEMINI_POOL if pooled and model == _AGY_GEMINI_POOL[0] else (model,)
    # Both spellings and effort variants can appear in bookings made before pooling.
    return tuple(prefix + member + suffix for member in models for prefix in ("agy:", "agy/")
                 for suffix in ("", *("-" + effort for effort in _AGY_EFFORTS)))


def _down_seconds(down_s):
    """Validated PLANGRAPH_LEG_DOWN_S, capped at RESET_CAP_S; never raises.

    An invalid value falls back to 1800. The 24 h cap holds on flat fallback
    down_s bookings (D-3685, D-6082): an explicit down_s or a large
    PLANGRAPH_LEG_DOWN_S never parks a leg for days when no reset was parsed.
    """
    if down_s is not None:
        return min(down_s, RESET_CAP_S)
    try:
        value = float(os.environ.get('PLANGRAPH_LEG_DOWN_S', 1800))
    except (TypeError, ValueError):
        return 1800
    return min(value if math.isfinite(value) and value >= 0 else 1800, RESET_CAP_S)


class LegStateError(ValueError):
    """Not a provider limit response."""


def _redact(body, limit=300):
    body = re.sub(r"(?i)\bBearer\s+[^\s\"',;]+", "[REDACTED]", body)
    body = re.sub(r"(?i)\bsk-[\w-]+", "[REDACTED]", body)
    body = re.sub(r"(?i)(?:api[_-]?key|access[_-]?token|authorization)\s*[\"']?\s*[:=]\s*[\"']?[^\s\"',;}]+", "[REDACTED]", body)
    body = re.sub(r"\b[A-Za-z0-9_+/=-]{32,}\b", "[REDACTED]", body)
    return body[:limit]


#: D-3685: cooldown units by full word, so the match is longest-first with a
#: word boundary ("500ms" is 0.5 s, never 500 minutes). "ms"/milliseconds are
#: milliseconds; an unknown unit makes the whole reset unparsed (None), never
#: a misread.
_UNITS = {'ms': .001, 'msec': .001, 'msecs': .001,
          'millisecond': .001, 'milliseconds': .001,
          's': 1, 'sec': 1, 'secs': 1, 'second': 1, 'seconds': 1,
          'm': 60, 'min': 60, 'mins': 60, 'minute': 60, 'minutes': 60,
          'h': 3600, 'hr': 3600, 'hrs': 3600, 'hour': 3600, 'hours': 3600,
          'd': 86400, 'day': 86400, 'days': 86400}

_COOLDOWN_PREFIX = re.compile(r"resets?\s+(?:in|after)\s+", re.I)
_COOLDOWN_PAIR = re.compile(r"\s*(\d+(?:\.\d+)?)\s*([a-z]+)", re.I)


def _reset_seconds(body):
    """Return an explicit prose cooldown, keeping zero distinct from absent."""
    match = _COOLDOWN_PREFIX.search(body)
    if match is None:
        return None
    total, pos, seen = 0.0, match.end(), False
    while True:
        pair = _COOLDOWN_PAIR.match(body, pos)
        if pair is None:
            return total if seen else None
        factor = _UNITS.get(pair[2].lower())
        if factor is None:
            return None  # unknown unit: the whole reset is unparsed
        total += float(pair[1]) * factor
        pos, seen = pair.end(), True


_TRY_AGAIN_AT = re.compile(
    r"try again at\s+(?:([a-z]{3})[a-z]*\.?\s+(\d{1,2})(?:st|nd|rd|th)?,?\s+(?:(\d{4})\s+)?)?"
    r"(\d{1,2}):(\d{2})\s*([ap]m)", re.I)
_MONTHS = ("jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec")


def _try_again_at(body, now):
    """The wall-clock reset of a Codex usage-limit reply ("try again at Nov 27th, 2026 8:24 PM"), in the
    host's local zone as the Codex client prints it; a time without a date is the next such time."""
    match = _TRY_AGAIN_AT.search(body)
    if match is None:
        return None
    month, day, year, hour, minute, meridiem = match.groups()
    hour = int(hour) % 12 + (12 if meridiem.lower() == "pm" else 0)
    if month is not None and month.lower() not in _MONTHS:
        return None
    local = time.localtime(now)
    try:
        if month is None:
            stamp = time.mktime((local.tm_year, local.tm_mon, local.tm_mday, hour, int(minute), 0, 0, 0, -1))
            return stamp if stamp > now else stamp + 86400
        stamp = time.mktime((int(year or local.tm_year), _MONTHS.index(month.lower()) + 1, int(day),
                             hour, int(minute), 0, 0, 0, -1))
    except (ValueError, OverflowError):
        return None
    return stamp if stamp > now else None


def _elapsed_cooldown(headers, body):
    """True for an explicitly elapsed cooldown (D-3685): nothing to book.

    "reset after 0s"/"resets in 0s" prose or a retry-after header of 0 say the
    window already passed: no writer books a limit row or a down_s fallback
    for it (a shared rule, so the booking paths cannot drift apart).
    """
    try:
        if float(headers.get('retry-after', 'nan')) == 0:
            return True
    except (TypeError, ValueError):
        pass
    return _reset_seconds(body) == 0


def _reset(headers, body, now):
    reset = None
    for key in ("retry-after", "x-ratelimit-reset"):
        value = headers.get(key)
        if value is None:
            continue
        try:
            number = float(value)
            if math.isfinite(number) and number >= 0:
                reset = now + number if key == "retry-after" else number
                break
        except (ValueError, TypeError):
            try:
                reset = parsedate_to_datetime(value).timestamp()
                break
            except (ValueError, TypeError, OverflowError):
                try:
                    reset = datetime.fromisoformat(value.replace("Z", "+00:00")).timestamp()
                    break
                except (ValueError, TypeError, AttributeError):
                    pass
    if reset is None:
        # D-3685: OmniRoute prints "(reset after 3h 12m 5s)"; accept "reset
        # after" as well as "resets in" over the same unit parsing.
        total = _reset_seconds(body)
        if total is not None:
            # "reset after 0s": the cooldown already elapsed, nothing to book.
            reset = now + total if total > 0 else None
        else:
            reset = _try_again_at(body, now)
    return reset if reset is not None and math.isfinite(reset) else None


class LegStateStore:
    def __init__(self, path):
        self.path = Path(path).absolute()

    def _connect(self):
        self.path.parent.mkdir(parents=True, exist_ok=True)
        from .private_io import create_private
        self.permissions_secure = create_private(self.path)
        db = sqlite3.connect(self.path)
        db.row_factory = sqlite3.Row
        from .private_io import secure_sqlite_files
        self.permissions_secure = secure_sqlite_files(self.path) and self.permissions_secure
        db.execute("""CREATE TABLE IF NOT EXISTS leg_events (
            id INTEGER PRIMARY KEY, leg_key TEXT, account TEXT, combo TEXT,
            status INTEGER, body_excerpt TEXT, retry_after_s REAL, reset_at REAL,
            ts REAL, caller TEXT, source TEXT)""")
        return db

    def record_provider_response(self, leg, status, body, headers, caller, now=None, account=None, combo=None):
        leg = quota_key(leg)
        now = time.time() if now is None else now
        headers = {str(k).lower(): v for k, v in (headers or {}).items()}
        if type(status) is not int or status not in (429, 402) or not caller or not str(caller).strip():
            raise LegStateError("requires provider 429/402 and caller")
        if not isinstance(body, str) or (not body.strip() and not any(headers.get(k) for k in ("retry-after", "x-ratelimit-reset"))):
            raise LegStateError("requires provider body or reset header")
        if not isinstance(leg, str) or not leg.strip():
            raise LegStateError("requires provider/model leg")
        # D-3685: an explicitly elapsed cooldown books nothing -- no reset-less
        # limit row that would read "limited" for REPROBE_MINUTES.
        if _elapsed_cooldown(headers, body):
            return
        reset = _reset(headers, body, now)
        with self._connect() as db:
            db.execute("INSERT INTO leg_events VALUES (NULL,?,?,?,?,?,?,?,?,?,?)", (leg, account, combo, status, _redact(body), None if reset is None else reset - now, reset, now, caller, "provider-response"))

    def record_probe_pass(self, leg, caller, now=None, account=None, combo=None, *, recovered=()):
        """Record liveness and retire the verified 429 bookings captured before the call."""
        leg = agy_model_key(leg)
        if not caller:
            raise LegStateError("requires successful provider response caller")
        with self._connect() as db:
            db.execute("INSERT INTO leg_events VALUES (NULL,?,?,?,?,?,?,?,?,?,?)", (leg, account, combo, 200, "", None, None, time.time() if now is None else now, caller, "provider-probe"))
            db.executemany("UPDATE leg_events SET source='recovered-' || source WHERE id=? "
                           "AND status=429 AND source IN ('harness-stderr','provider-response')",
                           ((event_id,) for event_id in recovered))

    def reserve_quota_reprobe(self, leg, interval, *, now):
        """Claim one probe per pool interval and capture only unscoped bookings it can verify."""
        pool = quota_key(leg)
        keys = _event_keys(pool, pool.startswith("agy:"))
        matching = "leg_key IN (" + ",".join("?" for _ in keys) + ") AND ts<=?"
        with self._connect() as db:
            db.execute("BEGIN IMMEDIATE")
            recent = db.execute(
                "SELECT 1 FROM leg_events WHERE " + matching + " AND ts>? AND "
                "(source IN ('liveness-probe','review-liveness-probe','provider-probe',"
                "'probe_failed_leg_serving','agy-quota-reprobe','quota-reprobe') OR "
                "(status=429 AND caller='review-probe' AND source IN ('harness-stderr','provider-response'))) LIMIT 1",
                (*keys, now, now - interval),
            ).fetchone()
            if recent:
                return None
            booked = db.execute(
                "SELECT id FROM leg_events WHERE " + matching + " AND status=429 "
                "AND source IN ('harness-stderr','provider-response') AND account IS NULL AND combo IS NULL",
                (*keys, now),
            )
            recovery = tuple(row['id'] for row in booked)
            db.execute("INSERT INTO leg_events (leg_key,status,ts,caller,source) "
                       "VALUES (?,0,?,'review-probe','quota-reprobe')", (pool, now))
            return recovery

    def reserve_agy_reprobe(self, leg, interval, *, now):
        """Keep the existing Antigravity reservation entry point."""
        return self.reserve_quota_reprobe(leg, interval, now=now)

    def record_probe_fail(self, leg, reason, caller, now=None, down_s=None, account=None, combo=None, *, serving=False, stderr_excerpt=''):
        if not leg or not caller or not reason:
            raise LegStateError('requires leg, reason and caller')
        leg = agy_model_key(leg)
        now = time.time() if now is None else now
        down_s = None if serving else _down_seconds(down_s)  # capped at RESET_CAP_S
        source = ('probe_failed_leg_serving' if serving
                  else 'review-liveness-probe' if caller == 'review-probe'
                  else 'liveness-probe')
        with self._connect() as db:
            db.execute('INSERT INTO leg_events VALUES (NULL,?,?,?,?,?,?,?,?,?,?)',
                       (leg, account, combo, 503, _redact(reason) + (': ' + _redact(stderr_excerpt, 400) if stderr_excerpt else ''), down_s,
                        None if serving else now + down_s, now, caller, source))

    def last_probe_ts(self, leg):
        """Successful probe evidence only: a failed probe is not fresh evidence."""
        leg = agy_model_key(leg)
        if not self.path.exists():
            return None
        try:
            with sqlite3.connect(self.path.as_uri() + '?mode=ro', uri=True) as db:
                return db.execute("SELECT max(ts) FROM leg_events WHERE leg_key=? AND source='provider-probe'", (leg,)).fetchone()[0]
        except sqlite3.Error:
            return None

    def last_probe_attempt_ts(self, leg, now=None):
        """The newest probe attempt (pass or fail); single-flight reuse only."""
        leg = agy_model_key(leg)
        if not self.path.exists():
            return None
        try:
            with sqlite3.connect(self.path.as_uri() + '?mode=ro', uri=True) as db:
                return db.execute(
                    "SELECT max(ts) FROM leg_events WHERE leg_key=? AND ts<=? "
                    "AND source IN ('liveness-probe','review-liveness-probe','provider-probe','probe_failed_leg_serving')",
                    (leg, time.time() if now is None else now),
                ).fetchone()[0]
        except sqlite3.Error:
            return None

    def record_harness_limit(self, leg, line, caller, now=None, account=None, combo=None, down_s=None, *, harness=None):
        if not leg or not caller or not line.strip():
            raise LegStateError('requires leg, quota line and caller')
        # An elapsed cooldown permits neither a fallback booking nor a reset-less limit.
        if _elapsed_cooldown({}, line):
            return
        is_agy_harness = harness in (None, 'agy')
        leg = quota_key(leg) if is_agy_harness else leg
        now = time.time() if now is None else now
        reset = _reset({}, line, now)
        if reset is None and down_s is not None:
            # D-3605 (a): no provider reset time; _down_seconds is capped, so
            # the fallback stays inside RESET_CAP_S like every other booking.
            reset = now + _down_seconds(down_s)
        with self._connect() as db:
            db.execute("INSERT INTO leg_events VALUES (NULL,?,?,?,?,?,?,?,?,?,?)",
                       (leg, account, combo, 429, _redact(line),
                        None if reset is None else reset - now, reset, now, caller, 'harness-stderr'))

    def record_auth_required(self, leg):
        """Block this host's leg until a successful probe and report the first refusal."""
        leg = agy_model_key(leg)
        with self._connect() as db:
            result = db.execute(
                "INSERT INTO leg_events"
                " SELECT NULL,?,NULL,NULL,401,'auth_required',NULL,NULL,?,'spawner:harness','harness-auth'"
                " WHERE COALESCE((SELECT source FROM leg_events WHERE leg_key=? AND"
                " source IN ('harness-auth','provider-probe') ORDER BY ts DESC,id DESC LIMIT 1),'')"
                " <> 'harness-auth'",
                (leg, time.time(), leg))
            return result.rowcount == 1

    def leg_status(self, leg, now=None, account=None, combo=None, *, harness=None):
        is_agy_harness = harness in (None, "agy")
        model_key = agy_model_key(leg) if is_agy_harness else leg
        leg = quota_key(leg) if is_agy_harness else leg
        agy = is_agy_harness and isinstance(leg, str) and leg.startswith("agy:")
        ttl = RESET_CAP_S if agy else EVIDENCE_TTL_S
        keys = _event_keys(leg, agy)
        now = time.time() if now is None else now
        if not self.path.exists() or self.path.stat().st_size == 0:
            return {"state": "ok", "evidence": None}
        try:  # Read-only: no database creation or expiry mutation.
            with sqlite3.connect(self.path.as_uri() + "?mode=ro", uri=True) as db:
                db.row_factory = sqlite3.Row
                rows = db.execute(
                    "SELECT * FROM leg_events WHERE leg_key IN (" + ",".join("?" for _ in keys) + ") AND " + _SCOPE
                    + " AND ts<=? AND source NOT LIKE 'recovered-%' "
                    "AND source NOT IN ('agy-quota-reprobe','quota-reprobe') ORDER BY ts DESC,id DESC",
                    (*keys, account, combo, now))
                rows = list(rows)
                auth = next((r for r in rows if r['leg_key'] == model_key and
                             r['source'] in ('harness-auth', 'provider-probe')), None)
                if auth is not None and auth['source'] == 'harness-auth':
                    return {'state': 'down', 'reason': 'auth_required', 'evidence': _event_evidence(auth)}
                if agy and leg == "agy:" + _AGY_GEMINI_POOL[0]:
                    # A real success can clear the pool's limit. Probe failures
                    # and other liveness evidence still belong to the model probed.
                    booking = _held_booking(rows)
                    if booking is not None and now < _limit_end(booking):
                        return {'state': 'limited', 'evidence': _event_evidence(booking)}
                    model_keys = _event_keys(model_key, agy, pooled=False)
                    rows = [r for r in rows if r is booking or
                            (r['leg_key'] in model_keys and r['source'] not in _LIMIT_SOURCES)]
                # Serving evidence supersedes older probe failures, NEVER provider limits.
                serving = next((i for i, r in enumerate(rows) if r['source'] == 'probe_failed_leg_serving'), len(rows))
                rows = iter(r for i, r in enumerate(rows) if r['source'] != 'probe_failed_leg_serving'
                            and (r['source'] not in ('liveness-probe', 'review-liveness-probe') or i < serving))
                row = next(rows, None)
                if row is not None and row['status'] == 200 and not _real_success(row):
                    # A real 429 outranks a later provider-probe 200 until its reset.
                    held = _held_booking(list(rows))
                    if held is not None and now < _limit_end(held):
                        return {'state': 'limited', 'evidence': _event_evidence(held)}
                if row is None or row["status"] == 200:
                    return {"state": "ok", "evidence": None}
                evidence = _event_evidence(row)
                if row['source'] in ('liveness-probe', 'review-liveness-probe'):
                    # Two consecutive writer probe failures (or one scheduled review probe failure) book down; serving breaks the streak.
                    streak = 2 if row['source'] == 'review-liveness-probe' else 1
                    behind = None
                    for older in rows:
                        if older['source'] in ('liveness-probe', 'review-liveness-probe') and older['status'] == 503:
                            # A live predecessor must exist when this failure books
                            # the streak; its later expiry cannot unbook that down window.
                            streak += int(row['ts'] < min(older['ts'] + ttl, older['reset_at'] or older['ts']))
                        else:
                            behind = older
                            break
                    # A failed recovery probe leaves the active provider window in force.
                    if (behind is not None and behind['source'] in _LIMIT_SOURCES
                            and now < _limit_end(behind)):
                        return {"state": "limited", "evidence": _event_evidence(behind)}
                    if now >= row['ts'] + ttl:
                        return {'state': 'reprobe', 'evidence': evidence}
                    reset = row["reset_at"]
                    down = streak >= 2 and reset is not None and now < reset
                    return {'state': 'down' if down else 'reprobe', 'evidence': evidence}
                if row['source'] not in _LIMIT_SOURCES and now >= row['ts'] + ttl:
                    return {'state': 'reprobe', 'evidence': evidence}
                reset = row["reset_at"]
                state = "limited" if now < _limit_end(row) else ("ok" if reset is not None else "reprobe")
                return {"state": state, "evidence": evidence}
        except (sqlite3.Error, OSError):
            return {"state": "ok", "evidence": None}

    def agy_probe_status(self, leg, now=None):
        """Find a booked 429 for the model across the exact routing scopes."""
        now = time.time() if now is None else now
        status = self.leg_status(leg, now=now)
        if status['state'] == 'limited' or not self.path.exists():
            return status
        pool_key = quota_key(leg)
        keys = _event_keys(pool_key, pool_key.startswith("agy:"))
        placeholders = ",".join("?" for _ in keys)
        try:
            with sqlite3.connect(self.path.as_uri() + "?mode=ro", uri=True) as db:
                scopes = db.execute(
                    f"SELECT DISTINCT account, combo FROM leg_events WHERE leg_key IN ({placeholders}) "
                    "AND status=429 AND (account IS NOT NULL OR combo IS NOT NULL) "
                    "AND ts<=? AND COALESCE(reset_at, ts+?)>?",
                    (*keys, now, REPROBE_MINUTES * 60, now),
                ).fetchall()
        except (sqlite3.Error, OSError):
            return status
        for account, combo in scopes:
            scoped = routing_status(self.leg_status(leg, now=now, account=account, combo=combo))
            if scoped['state'] == 'limited' and scoped['evidence']['status'] == 429:
                return scoped
        return status

    def active_limit_window(self, now=None):
        """Age of the oldest active provider limit so run-record scans reach uncapped resets."""
        now = time.time() if now is None else now
        if not self.path.exists() or self.path.stat().st_size == 0:
            return 0
        try:
            with sqlite3.connect(self.path.as_uri() + "?mode=ro", uri=True) as db:
                oldest = db.execute(
                    "SELECT min(ts) FROM leg_events WHERE source IN ('harness-stderr', 'provider-response') "
                    "AND reset_at>? AND ts<=?",
                    (now, now),
                ).fetchone()[0]
        except (sqlite3.Error, OSError):
            return 0
        return 0 if oldest is None else max(0.0, now - oldest)

    def last_probe_outcome(self, leg):
        """Newest probe attempt as a reusable single-flight outcome, else None."""
        leg = agy_model_key(leg)
        if not self.path.exists():
            return None
        try:
            with sqlite3.connect(self.path.as_uri() + '?mode=ro', uri=True) as db:
                db.row_factory = sqlite3.Row
                row = db.execute("SELECT source, body_excerpt, ts FROM leg_events WHERE leg_key=? AND source IN ('liveness-probe','review-liveness-probe','provider-probe','probe_failed_leg_serving') ORDER BY ts DESC,id DESC LIMIT 1", (leg,)).fetchone()
        except sqlite3.Error:
            return None
        if row is None:
            return None
        ok = row['source'] == 'provider-probe'
        return dict(ok=ok, reason='' if ok else (row['body_excerpt'] or 'probe failed'), ts=row['ts'])


def _event_evidence(row):
    evidence = {key: row[key] for key in ("status", "body_excerpt", "reset_at", "ts", "caller")}
    return dict(evidence, event_id=row['id'])


def _real_success(row):
    """A 200 from a real call. A probe caller's pass is not one: the probe never exercises real quota."""
    return row['source'] == 'provider-probe' and row['caller'] not in PROBE_CALLERS


def _held_booking(rows):
    """The quota window that holds longest among overlapping bookings newer than the last real success."""
    bookings = []
    for row in rows:
        if _real_success(row):
            break
        if row['source'] in _LIMIT_SOURCES:
            bookings.append(row)
    return max(bookings, key=_limit_end, default=None)


def _limit_end(row):
    reset = row["reset_at"]
    return row["ts"] + REPROBE_MINUTES * 60 if reset is None else reset


def _default_store():
    return LegStateStore(Path(os.environ.get("XDG_STATE_HOME", Path.home() / ".local/state")) / "plangraph" / "leg-state.sqlite")


def record_provider_response(leg, status, body, headers, caller, now=None, account=None, combo=None):
    return _default_store().record_provider_response(leg, status, body, headers, caller, now, account, combo)


def record_probe_pass(leg, caller, now=None, account=None, combo=None, *, recovered=()):
    """Record a probe pass in the default store."""
    return _default_store().record_probe_pass(leg, caller, now, account, combo, recovered=recovered)


def reserve_agy_reprobe(leg, interval, *, now):
    """Reserve a scheduled Antigravity probe in the default store."""
    return reserve_quota_reprobe(leg, interval, now=now)


def reserve_quota_reprobe(leg, interval, *, now):
    """Reserve a limited provider probe in the default store."""
    return _default_store().reserve_quota_reprobe(leg, interval, now=now)


def record_harness_limit(leg, line, caller, now=None, account=None, combo=None, down_s=None, *, harness=None):
    return _default_store().record_harness_limit(leg, line, caller, now, account, combo, down_s, harness=harness)


def record_auth_required(leg):
    """Record the first login failure in this host's leg store."""
    return _default_store().record_auth_required(leg)


def leg_status(leg, now=None, account=None, combo=None, *, harness=None):
    return _default_store().leg_status(leg, now, account, combo, harness=harness)


def agy_probe_status(leg, now=None):
    return _default_store().agy_probe_status(leg, now=now)


def record_probe_fail(leg, reason, caller, now=None, down_s=None, account=None, combo=None, *, serving=False, stderr_excerpt=''):
    return _default_store().record_probe_fail(leg, reason, caller, now, down_s, account, combo, serving=serving, stderr_excerpt=stderr_excerpt)


def last_probe_ts(leg):
    return _default_store().last_probe_ts(leg)


def last_probe_attempt_ts(leg, now=None):
    return _default_store().last_probe_attempt_ts(leg, now=now)


def last_probe_outcome(leg):
    return _default_store().last_probe_outcome(leg)


def model_admitted(model, *, enabled=False):
    """Shared catalog policy; live authority replaces only local availability."""
    from .resolver import catalog_row_admitted
    from plangraph.mimo_policy import mimo_path_allowed
    mid = str(model.get('id') or model.get('model_id') or '')
    admission = dict(model, available=1) if enabled else model
    return (mimo_path_allowed(mid) and catalog_row_admitted(admission)
            and not (enabled and model.get('disabled'))
            and str(model.get('status', 'active')).lower() in ('active', '')
            and not (mid.lower().startswith('cxa/')
                     and not mid.lower().startswith('cxa/gpt-6-luna')))


class DiscoveryFailed(list):
    """The empty result of a model discovery that failed (timeout, missing binary, error)."""

    def __init__(self, reason):
        super().__init__()
        self.reason = reason


def harness_error_reason(text):
    """Name a managed-service collision while leaving other diagnostics to the caller."""
    if re.search(r'Managed service port \d+ on \S+ is already in use', str(text or ''), re.I):
        return 'managed_service_port_conflict'
    return None


def routing_status(status):
    """Keep legacy harness cooldowns for outages and auth distinct from quota."""
    evidence = status.get('evidence') or {}
    if status['state'] != 'limited' or evidence.get('caller') != 'spawner:harness':
        return status
    body = (evidence.get('body_excerpt') or '').lower()
    if body.startswith('model_unavailable:'):
        return dict(status, state='down', reason='model_unavailable')
    if body.startswith(('http 429:', 'http 402:')):
        return status
    if body.startswith('http 503:') or busy_refusal(body):
        return dict(status, state='down', reason='provider_busy')
    auth = CREDIT_AUTH_MARKER.search(body)
    if auth and auth[0].startswith(('unauthori', 'authentication ', 'invalid api key')):
        return dict(status, state='down', reason='auth_refused')
    return status


def gateway_address(url):
    """Read a validated gateway URL's TCP address without retaining credentials."""
    from urllib.parse import urlsplit
    from .opencode_render import _is_valid_url
    if not _is_valid_url(url):
        return None
    try:
        parts = urlsplit(url)
        if parts.hostname:
            return parts.hostname, parts.port or (443 if parts.scheme == 'https' else 80)
    except ValueError:
        pass
    return None


def gateway_launch_address(model):
    """Resolve the listener from the same rendered config a gateway review launches with."""
    import json
    from plangraph.routing_errors import SpawnRefused
    from .opencode_overlay import review_child_env
    provider = model.split('/', 1)[0]
    if provider not in ('mimo', 'omniroute') or '/' not in model:
        return None
    try:
        config = json.loads(review_child_env(model).get('OPENCODE_CONFIG_CONTENT', '{}'))
    except (ValueError, SpawnRefused):
        return None
    for name in ('providers', 'provider'):
        block = config.get(name) if isinstance(config, dict) else None
        block = block.get(provider) if isinstance(block, dict) else None
        if not isinstance(block, dict):
            continue
        for section in ('settings', 'options'):
            values = block.get(section)
            if isinstance(values, dict) and (address := gateway_address(values.get('baseURL'))):
                return address
    return None


def tcp_gateway_probe(address):
    """Check the launch listener without sending a request or credentials."""
    import socket
    try:
        socket.create_connection(address, timeout=1).close()
    except (OSError, ValueError):
        return False
    return True


class LegAdapter:
    """Explicit opt-in reader; one cached boundary shared by routing and probes.

    Discovery names actual standalone identities, never combo/request aliases.
    Failures retain the previous snapshot but never admit from it as healthy.
    """

    def __init__(self, store, provider, models=None, *, enabled=False,
                 clock=time.monotonic, ttl_s=60, gateway_probe=None, host_probes=None):
        """Cache management evidence and optional launch listener checks for one TTL."""
        self.store, self.provider = store, provider
        self.models = self.standalone_models if models is None else models
        self.enabled, self.clock, self.ttl_s = enabled, clock, ttl_s
        self.gateway_probe = gateway_probe
        self.host_probes = host_probes
        self._host_refusals = {}
        self._launch_addresses, self._listeners = {}, {}
        self._at, self._states, self._served = None, {}, set()
        self._quarantined = set()
    def __getattr__(self, name):
        return getattr(self.store, name)
    @staticmethod
    def standalone_models():
        """Standalone model ids; a failed discovery is an empty :class:`DiscoveryFailed`."""
        import subprocess
        from plangraph._loaded_identity import harness_path
        from .clients import resolve_harness_client
        from .opencode_render import drop_parent_only_env
        env = drop_parent_only_env(dict(os.environ))
        env['PATH'] = harness_path(env)
        executable, searched = resolve_harness_client('opencode', env)
        missing = 'harness_not_found opencode ' + searched
        if executable is None:
            return DiscoveryFailed(missing)
        try:
            result = subprocess.run([executable, 'models', '--standalone'], capture_output=True,
                                    text=True, timeout=8, shell=False, check=True,
                                    env=env)
        except FileNotFoundError:
            return DiscoveryFailed(missing)
        except (OSError, subprocess.SubprocessError) as exc:
            return DiscoveryFailed(harness_error_reason(getattr(exc, 'stderr', None)) or type(exc).__name__)
        return result.stdout.splitlines()
    @staticmethod
    def identity(model):
        return re.sub(r'(claude-sonnet-5-5)-(?:medium|high|xhigh|max)$', r'\1', model)

    def __call__(self, leg, **kwargs):
        return self.leg_status(leg, **kwargs)

    def quarantine(self, leg):
        if self.enabled:
            self.leg_status(leg)
            self._quarantined.add(self.identity(leg))

    def _gateway_unreachable(self, leg):
        """Check each resolved launch address once per snapshot refresh."""
        if self.gateway_probe is None:
            return False
        if leg not in self._launch_addresses:
            self._launch_addresses[leg] = gateway_launch_address(leg)
        address = self._launch_addresses[leg]
        if address is None:
            return False
        management = gateway_address(getattr(self.provider, 'base_url', None))
        if not self._error and address == management:
            return False
        if address not in self._listeners:
            self._listeners[address] = self.gateway_probe(address)
        return not self._listeners[address]

    def leg_status(self, leg, **kwargs):
        """Read the selected leg's availability, including its own launch listener."""
        stored = self.store.leg_status(leg, **kwargs) if self.store is not None else None
        if stored and stored.get('reason') == 'auth_required':
            return stored
        if (not self.enabled or kwargs.get('harness') == 'codex' or leg.startswith((
                "agy:", "agy/", "gemini-4-hydrogen-", "gemini-4-argon-", "gemini-4-neon-", "claude-sonnet-5-5"))):
            return stored
        from .resolver import OPERATOR_REMOVED_MODELS
        if leg in OPERATOR_REMOVED_MODELS:
            return dict(state='unavailable', evidence=None)
        now = self.clock()
        if self._at is None or now - self._at >= self.ttl_s:
            from .quota_snapshots import OmniRouteAuthRefused
            self._auth_error = None
            self._listeners.clear()
            self._launch_addresses.clear()
            self._host_refusals = self.host_probes() if self.host_probes is not None else {}
            try:
                states = self.provider.snapshot()
                listed = self.models() if callable(self.models) else self.models
                if isinstance(listed, DiscoveryFailed):
                    if listed.reason.startswith('harness_not_found '):
                        raise FileNotFoundError(listed.reason)
                    # Not "every model is unlisted": keep the snapshot-error retry and probe.
                    raise RuntimeError(f'model discovery failed: {listed.reason}')
                served = {self.identity(mid) for mid in listed}
                self._states, self._served = states, served
                self._quarantined.clear()
                self._error = None if states else 'unreachable'
            except OmniRouteAuthRefused as exc:
                self._error = str(exc)
                self._auth_error = exc.evidence
            except FileNotFoundError as exc:
                if str(exc).startswith('harness_not_found '):
                    self._error = f'harness_missing: {exc}'
                else:
                    self._error = f'leg_state_snapshot_error: FileNotFoundError: {_redact(str(exc))}'
            except Exception as exc:
                self._error = f'leg_state_snapshot_error: {type(exc).__name__}: {_redact(str(exc))}'
            self._at = now
        if refusal := self._host_refusals.get(leg):
            return dict(state='down', reason='not_served_on_host', evidence=dict(reason=refusal))
        if not self._auth_error and self._gateway_unreachable(leg):
            return dict(state='down', reason='gateway_unreachable', evidence=None)
        if self._error:
            return dict(state='down' if self._auth_error or self._error.startswith('harness_missing:') else 'unknown', reason=self._error,
                        evidence=dict(self._auth_error) if self._auth_error else None)
        identity = self.identity(leg)
        if identity in self._quarantined and self.store is not None:
            quarantined = routing_status(stored)
            if quarantined['state'] in ('limited', 'down'):
                return quarantined
        if identity not in self._served or identity in self._quarantined:
            return dict(state='down', reason='not_listed', evidence=None)
        from .catalog_seed import omniroute_provider_id
        wanted = omniroute_provider_id(leg.split('/')[0])
        provider = self._states.get(wanted)
        if provider is None:   # name the slug looked up: the snapshot lists providers by gateway slug
            return dict(state='down', reason='unreachable', evidence=dict(looked_up_provider=wanted))
        if provider.stale:
            return dict(state='unknown', reason='stale', evidence=None)
        if not provider.available:
            if getattr(provider, 'reason', '') == 'rate_limited':
                from .quota_snapshots import _ts
                reset = _ts(provider.until)
                wall_now = kwargs.get('now')
                if reset is not None and reset > (time.time() if wall_now is None else wall_now):
                    return dict(state='limited', reason='rate_limited', evidence=dict(reset_at=reset))
            return dict(state='down', reason='provider_inactive', evidence=None)
        if stored is not None:
            # Only a scheduled review-probe down booking overrides a healthy snapshot.
            if stored.get('state') == 'down' and (stored.get('evidence') or {}).get('caller') == 'review-probe':
                return dict(stored, reason=stored.get('reason') or 'down')
        return dict(state='ok', reason='ok', evidence=None)
