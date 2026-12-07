"""The keeper Store: authorisation, transactions, audit and the verb helpers.

``Store`` is the only object that mutates keeper state.  Every verb takes an
already-authenticated :class:`Principal`, authorises it, validates the request,
runs one transaction, and writes exactly one ``audit_log`` row — including for
refusals, which commit only that audit row.  Verbs are grouped by
responsibility: ``store_create`` (definitions), ``store_verbs`` (the lifecycle),
``store_reap`` (the reaper) and ``store_read`` (views); the shared plumbing —
row hydration, the timestamp codec, event append and the evidence checks —
lives in ``store_support``.
"""
from __future__ import annotations

import hashlib
import json
import logging
import math
from contextlib import contextmanager
from contextvars import ContextVar
from datetime import datetime, timezone

from .. import views
from . import auth, evidence
from . import db_errors
from .worker_policy import check_identity
from .errors import Refused
from .store_answer import AnswerMixin
from .store_audit_meta import AuditMetaMixin
from .store_bus_hosts import BusHostsMixin
from .store_cards import CardsMixin
from .store_close import CloseMixin
from .store_context import ContextMixin
from .store_create import CreateMixin
from .store_legacy import LegacyMixin
from .store_input import InputMixin
from .store_metrics import MetricsMixin
from .store_names import NamesMixin
from .store_needs import NeedsMixin
from .store_outbox import OutboxMixin
from .store_withdraw import WithdrawMixin
from .store_reopen import ReopenMixin
from .store_kind import KindMixin
from .store_changelog import ChangelogMixin
from .store_ops import OpsMixin
from .store_oversight import OversightMixin
from .store_read import ReadMixin
from .store_rehome import RehomeMixin
from .store_reap import ReapMixin
from .store_review import ReviewMixin
from .store_runs import RunsMixin
from .store_support import ItemCache, SupportMixin, iso, parse_iso
from .store_tokens import TokensMixin
from .store_verbs import VerbsMixin
from .store_waiver import WaiverMixin
from .store_worker import WorkerMixin
from .store_jev import JevMixin
from .store_messages import MessagesMixin
from .store_placement_rules import PlacementRulesMixin; from .store_host_samples import HostSamplesMixin

__all__ = ["Store", "Refused", "iso", "parse_iso"]

DEFAULT_LEASE_S = 7200
REVIEW_OVERDUE_S = 4 * 3600
LEASE_WARN_S = 15 * 60
ALERT_WINDOW_S = 7 * 86400

_LEASE_MIN, _LEASE_MAX = 60, 86400

_HTTP_RECEIPT = "http_write_receipt"
_http_write = ContextVar("keeper_http_write", default=None)


class _ReplayedWrite(Exception):
    """Return a committed reply found after taking the database write lock."""


def _request_hash(value):
    data = json.dumps(value, separators=(",", ":"), sort_keys=True)
    return hashlib.sha256(data.encode()).hexdigest()

# Exceptions raised by a verb that mean the request was malformed, not that the
# server crashed.  ``_run`` turns them into an audited ``Refused``.
_MALFORMED = (TypeError, ValueError, AttributeError, KeyError,
              *db_errors.PROGRAMMING)

#: X7b: evidence kinds a claimant may never attach for itself.  Only the router
#: puts legacy proof on an item, and only via ``add_evidence_router``.
ROUTER_ONLY_EVIDENCE_KINDS = frozenset({"commit"})


class Store(SupportMixin, InputMixin, CreateMixin, VerbsMixin, ReviewMixin,
            ReapMixin, ReadMixin, WaiverMixin, CloseMixin, LegacyMixin, OpsMixin,
            NamesMixin, RehomeMixin, RunsMixin, AnswerMixin, NeedsMixin,
            TokensMixin, OutboxMixin, WithdrawMixin, ReopenMixin, KindMixin,
            ChangelogMixin, AuditMetaMixin, CardsMixin, MetricsMixin,
            WorkerMixin, OversightMixin, JevMixin, MessagesMixin, BusHostsMixin,
            ContextMixin, PlacementRulesMixin, HostSamplesMixin):
    """State machine, locking and audit over one keeper connection."""

    def __init__(self, conn, clock=None, verifiers=None, ctx=None,
                 batch_roots=None):
        self.conn = conn
        self.clock = clock or (lambda: datetime.now(timezone.utc).timestamp())
        # Default to the real registry; tests inject fakes.  ``ctx`` supplies the
        # adapters the verifiers read through (``default_context`` in production).
        self.verifiers = dict(evidence.VERIFIERS if verifiers is None else verifiers)
        self.ctx = ctx
        # X7b: the directories ``close_on_decision`` may read a batch file from.
        # Empty by default, so the verb fails closed until the operator opts in.
        self.batch_roots = [str(r) for r in (batch_roots or [])]
        # B1: the OpBatch of an ``apply_ops`` in flight (``None`` otherwise).
        self._batch = None
        self._writing = 0       # open _write blocks: the cached item graph is bypassed meanwhile
        self._read_gen = None   # set on committed-read views: the cache generation read before the snapshot
        self._item_cache = ItemCache()
        self.default_lease = DEFAULT_LEASE_S
        self.review_overdue_s = REVIEW_OVERDUE_S
        self.lease_warn_s = LEASE_WARN_S
        self.alert_window_s = ALERT_WINDOW_S
        # Seat gate of the merged closes; the keeper setting ``require_seats`` (off by default).
        self.require_seats = False
        # Forge records of landings, kept for good: a merge-index scan works on a shallow copy of the
        # store, so the dict has to exist before the copy for the scan's answers to reach the server.
        self._landings = {}
        self._ctx_clock_box = {}   # decision clock by stamp; shared so a read view does not rebuild it per request
        self._review_missing_counts = {}  # shared by committed read copies and the alert digest
        self._named_landings = {}   # (key, default commit) -> the named merge's landed sha, read by the scan

    # ------------------------------------------------------------ time
    def now(self):
        return float(self.clock())

    @staticmethod
    def _iso(ts):
        return iso(ts)

    @staticmethod
    def _parse_iso(value):
        return parse_iso(value)

    # ------------------------------------------------------- transactions
    @contextmanager
    def _write(self):
        """One immediate write transaction; roll back on any failure.

        Inside ``apply_ops`` the batch already holds the transaction, so a
        single verb's own write block just runs in it.
        """
        if self._batch is not None:
            yield
            return
        self.conn.execute("BEGIN IMMEDIATE")
        self._writing += 1
        try:
            receipt = _http_write.get()
            if receipt is not None:
                result = self._http_write_result(receipt)
                if result is not None:
                    raise _ReplayedWrite(result)
            yield
        except BaseException:
            self.conn.execute("ROLLBACK")
            raise
        else:
            try:
                self.conn.execute("COMMIT")
            except BaseException:
                self.conn.execute("ROLLBACK")
                raise
        finally:
            self._writing -= 1
            self._item_cache.bump()

    def retry_http_write(self, principal, credential, request_key, action, route, body, call):
        """Replay a committed response for this credential and request key."""
        if isinstance(principal, auth.RunPrincipal):
            credential = f"run:{principal.token_id}"
        key = "!http/" + _request_hash([credential, request_key])
        fingerprint = _request_hash([action, route, body])
        receipt = (key, fingerprint)
        result = self._http_write_result(receipt)
        if result is not None:
            return result, True
        token = _http_write.set(receipt)
        try:
            return call(), False
        except _ReplayedWrite as replay:
            return replay.args[0], True
        finally:
            _http_write.reset(token)

    def _http_write_result(self, receipt):
        key, fingerprint = receipt
        row = self.conn.execute(
            "SELECT code,msg FROM audit_log WHERE key=? AND action=?",
            (key, _HTTP_RECEIPT)).fetchone()
        if row is None:
            return None
        if row["code"] != fingerprint:
            raise Refused("conflict", "idempotency key already used for a different request")
        return json.loads(row["msg"])

    def _finish_retryable_write(self, principal, result):
        """Append the receipt before the transaction that changed state commits."""
        receipt = _http_write.get()
        if receipt is not None:
            key, fingerprint = receipt
            self._audit(principal, _HTTP_RECEIPT, key, True, fingerprint, json.dumps(result))
        return result

    # -------------------------------------------------------------- audit
    def _audit(self, principal, action, key, ok, code="", msg="", now=None):
        self.conn.execute(
            "INSERT INTO audit_log(ts,actor,role,action,key,ok,code,msg)"
            " VALUES(?,?,?,?,?,?,?,?)",
            (iso(now if now is not None else self.now()),
             getattr(principal, "name", None), getattr(principal, "role", None),
             action, key, 1 if ok else 0, code or None, msg or None))
        if not ok and key is not None:
            self._alerts_count_refusal(
                key, now if now is not None else self.now())

    def _finding(self, key, code, msg, now):
        self.conn.execute(
            "INSERT INTO audit_findings(ts,key,code,msg) VALUES(?,?,?,?)",
            (iso(now), key, code, msg))
        self._alerts_raise_finding(key, code, msg, now)

    def audit_auth_failure(self, reason="", now=None):
        """Record a rejected authentication by reason only, never a token.

        The actor is ``?`` because no principal was resolved, and the message is
        capped so a caller cannot use a failure reason to bloat the audit log.
        """
        moment = now if now is not None else self.now()
        msg = str(reason or "")[:200]
        self.conn.execute(
            "INSERT INTO audit_log(ts,actor,role,action,key,ok,code,msg)"
            " VALUES(?,?,?,?,?,?,?,?)",
            (iso(moment), "?", None, "authenticate", None, 0, "forbidden", msg))

    def _check_principal(self, principal):
        """Refuse a principal whose stored row was revoked or changed:
        Re-read each verb so a token valid at authentication cannot keep acting
        after a revoke or role/project edit; refuse a stale or forged identity
        with no row too. The sole exception is the API reaper's synthetic
        ``system``/``system`` identity, which has no row of its own.
        """
        row = self.conn.execute("SELECT role,projects,active FROM principals WHERE name=?",
            (getattr(principal, "name", None),)).fetchone()
        check_identity(principal, row)
        if row is None:
            if (getattr(principal, "name", None) == "system"
                    and getattr(principal, "role", None) == "system"):
                return
            raise Refused("forbidden", "principal has no stored identity")
        if not row["active"]:
            raise Refused("forbidden", "principal is revoked or inactive")
        try:
            projects = json.loads(row["projects"] or "[]")
        except (ValueError, TypeError):
            projects = []
        if row["role"] != getattr(principal, "role", None) \
                or projects != list(getattr(principal, "projects", None) or []):
            raise Refused("forbidden", "principal changed since authentication")

    def _run(self, principal, action, key, fn, *, success_message=""):
        """Authorise/execute *fn*; audit success and every refusal."""
        now = self.now()
        # M2: ``_apply_ops_audited`` records a batch refusal (with its op
        # context); every other oversight refusal is recorded at this seam.
        self._oversight_denied_written = False

        def deny(exc):
            """Audit a verb-seam refusal for an authenticated oversight token."""
            if isinstance(principal, auth.OversightPrincipal) \
                    and not self._oversight_denied_written:
                self._record_oversight_refusal(principal, action, key, exc, now)

        try:
            from .worker_policy import check, check_project
            check(principal, action)
            check_project(self, principal, key)
            if isinstance(principal, auth.RunPrincipal):
                self._check_run_principal(principal, action, key, now)
            elif isinstance(principal, auth.OversightPrincipal):
                self._check_principal(principal)
                self._check_oversight_principal(principal, action, key, now)
                from . import oversight_policy
                oversight_policy.check_action(action)
            else:
                self._check_principal(principal)
                from .api_routes import check_sweep
                check_sweep(principal, action)
            result = fn(now)
        except Refused as exc:
            self._audit(principal, action, key, False, exc.code, exc.msg, now)
            deny(exc)
            raise
        except db_errors.INTEGRITY as exc:
            # A uniqueness/foreign-key violation is a lost race or duplicate.
            self._audit(principal, action, key, False, "conflict", str(exc), now)
            refused = Refused("conflict",
                              "keeper data conflicts with this request")
            deny(refused)
            raise refused from exc
        except _MALFORMED:
            # A malformed request (bad body shape, wrong parameter type) is a
            # validation refusal, not a crash.  ``_write`` has already rolled
            # back any partial transaction before we get here.  Log the
            # traceback for the operator, but name only the verb and key: the
            # request body may carry a token or other secret and must never
            # reach the log.
            logging.getLogger("plangraph.keeper").exception(
                "malformed input for %s %s", action, key)
            self._audit(principal, action, key, False, "validation",
                        "malformed input", now)
            refused = Refused("validation", "malformed input")
            deny(refused)
            raise refused
        except db_errors.OPERATIONAL as exc:
            # A concurrent writer holding the write lock is a lost race, not an
            # unhandled crash: report it as a conflict and audit the refusal.
            if "lock" not in str(exc).lower() and "busy" not in str(exc).lower():
                raise
            self._audit(principal, action, key, False, "conflict", str(exc), now)
            refused = Refused("conflict", "keeper database is busy")
            deny(refused)
            raise refused from exc
        if success_message is not None:
            self._audit(principal, action, key, True, "", success_message, now)
        return result

    # ---------------------------------------------------- authorisation
    @staticmethod
    def _require_role(principal, *roles):
        if principal.role not in roles:
            raise Refused("forbidden", f"role {principal.role!r} may not do this")

    @staticmethod
    def _may_manage(principal, project):
        """Router manages every project; an L1/oversight only its own."""
        if principal.role == "router":
            return True
        if principal.role in ("l1", "oversight") \
                and project in (principal.projects or []):
            return True
        raise Refused("forbidden", f"not allowed to manage project {project!r}")

    @staticmethod
    def _require_project(principal, project):
        """Workers and reviewers act only inside a project they are scoped to.

        An empty ``projects`` list means "no project", i.e. nothing is allowed.
        """
        if project not in (principal.projects or []):
            raise Refused("forbidden", f"not scoped to project {project!r}")

    def _get_or_refuse(self, key):
        item = self._item(key)
        if item is None:
            raise Refused("not_found", f"no item {key!r}")
        return item

    def _assert_unlocked(self, item):
        if item["state"] == "cancelled":
            raise Refused("locked", f"{item['key']} is cancelled")
        reviewed = self.conn.execute(
            "SELECT 1 FROM events WHERE key=? AND type IN"
            " ('review_passed','closed_on_decision','answered') LIMIT 1",
            (item["key"],)).fetchone()
        if reviewed is not None:
            raise Refused("locked", f"{item['key']} is DONE")

    # ------------------------------------------------- shared verb checks
    def add_evidence(self, principal, key, epoch, kind, ref, *, receipt=None):
        """The claimant evidence verb, fenced for the X7b legacy kinds.

        ``commit`` proves only "this sha is on main": no trailer binding, no
        claim-time window, no CI.  Only the router may attach it, and only
        through ``add_evidence_router``, so the claimant path refuses it.
        """
        if kind in ROUTER_ONLY_EVIDENCE_KINDS:
            return self._run(principal, "add_evidence", key,
                             lambda now: self._refuse_router_only_kind(kind))
        return super().add_evidence(principal, key, epoch, kind, ref, receipt=receipt)

    @staticmethod
    def _refuse_router_only_kind(kind):
        raise Refused("forbidden",
                      f"evidence kind {kind!r} is router-only: use"
                      " add_evidence_router")

    def _actor_or_delegate(self, principal, item):
        if isinstance(principal, auth.RunPrincipal):
            # M2B: a writer run token acts for the claim it is bound to (key
            # and epoch were re-checked in ``_run`` before this verb ran).
            if (principal.token_role == "writer"
                    and principal.key == item["key"]):
                return
            raise Refused("forbidden", "run token is bound to another item")
        if principal.name not in (item["claimed_by"], item["delegate"]):
            raise Refused("forbidden", "only the claimant or delegate may do this")

    def _epoch_ok(self, item, epoch):
        if item["epoch"] != int(epoch):
            raise Refused("epoch_stale",
                          f"epoch {epoch} != current {item['epoch']}")

    def _row_guard(self, cursor, key, expected_state, expected_epoch):
        """Refuse unless the guarded UPDATE hit exactly one expected row.

        A competing writer may have moved the item after our read but before
        the guarded write.  An epoch change is a lost race (``conflict``); a
        same-epoch state change is an ordinary ``bad_state``.
        """
        if cursor.rowcount == 1:
            return
        fresh = self._item(key)
        if fresh is None:
            raise Refused("not_found", f"no item {key!r}")
        if int(fresh["epoch"]) != int(expected_epoch):
            raise Refused("conflict", f"{key} changed under the transaction")
        raise Refused("bad_state",
                      f"{key} is {fresh['state']}, not {expected_state}")

    @staticmethod
    def _problem_affects(problem, affected):
        """Does *problem* concern one of the new/changed keys?

        ``views.validate`` reports whole-graph problems; create/edit must only
        be refused for the ones this batch introduces (a pre-existing broken
        neighbour is not the caller's fault).  A cycle is attributed if any node
        on it is new/changed; ``no_goal`` is global, so it concerns any batch.
        """
        if problem["key"] in affected:
            return True
        if problem["code"] == "cycle":
            nodes = problem["msg"].split(":", 1)[-1].replace(" ", "").split("->")
            return any(node in affected for node in nodes)
        return problem["code"] == "no_goal"

    def _validate(self, items, affected=()):
        """Validate the whole graph, refusing only problems touching *affected*."""
        problems = views.validate(items)
        affected = set(affected)
        problems = [p for p in problems if self._problem_affects(p, affected)]
        if not problems:
            return
        cycle = [p for p in problems if p["code"] == "cycle"]
        if cycle:
            raise Refused("cycle", cycle[0]["msg"])
        detail = "; ".join(f"{p['code']}:{p['key']}:{p['msg']}" for p in problems)
        raise Refused("validation", detail)

    def _lease_seconds(self, value):
        """Validate and clamp a requested lease to [60, 86400] seconds."""
        if value is None:
            return float(self.default_lease)
        if isinstance(value, bool) or not isinstance(value, (int, float)):
            raise Refused("validation", "lease_s must be a number")
        seconds = float(value)
        if math.isnan(seconds) or math.isinf(seconds):
            raise Refused("validation", "lease_s must be a finite number")
        return min(max(seconds, _LEASE_MIN), _LEASE_MAX)

    @staticmethod
    def _stored(field, value):
        if field == "evidence_kinds":
            return json.dumps(list(value))
        if field == "operator":
            return 1 if value else 0
        return value
