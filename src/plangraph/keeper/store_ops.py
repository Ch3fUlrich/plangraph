"""B1: the ``apply_ops`` verb for :class:`...store.Store`.

``apply_ops(principal, ops, batch_ref=None, base_seq=None, dry_run=False)``
applies a list of BATCH.md ops (create, edit, legacy_state, add_evidence,
close_on_decision, cancel, priority, rehome, set_kind, add_dep, remove_dep) in
ONE ``BEGIN IMMEDIATE`` transaction, all or nothing.  The router owns the verb;
an ``oversight`` principal may use it for its narrow grant only (see
:mod:`.oversight_policy`), with ``batch_ref`` required; a role ``l1`` principal
holding an ``apply_grants`` row may apply the ops of ``GRANT_OPS`` while every key
of the batch lies in a granted project (see ``_grant_gate``).  ``base_seq`` is an
optimistic precondition: a ``conflict`` when any touched key has events newer
than it, checked under the write lock.  ``dry_run`` performs every check and op
and then rolls the transaction back, so a dry run changes no state (an
oversight dry run writes no applied audit rows either; a refusal still records
its denial).  Every op runs the very same
inner function as its single verb (so the same auth/state checks), except that
the whole-graph validation is deferred: the single verbs' ``_validate_change``
calls are recorded while a batch is open, and the validation runs ONCE over the
final graph against the graph as it was when the lock was taken.  Later ops
therefore see the effects of earlier ones (create a leaf, then link it).

Any refusal, validation problem or error rolls back the items, edges, events
and evidence of the whole batch; the refusal names the op:
``op <n> <op> <key>: <code> <message>`` (``n`` is 1-based, like ``apply_batch.py``).

An oversight refusal is recorded whether the batch was real or a ``dry_run``:
the dry run changes no graph state and writes no *applied* row, but a denied
attempt still leaves its denied ``oversight_ops`` row and its alarm (the done
criterion "a denied attempt raises an alert row" holds for a probe too).

Slow I/O runs before the lock: evidence for a ``claimed``/``in_review`` item
that no earlier op of the batch moves is verified pre-lock, and the in-lock op
re-checks that item's state and epoch (else ``conflict``).  Evidence for an
item an earlier op creates or moves cannot exist pre-lock, so it is verified
in-lock; ``close_on_decision`` re-reads its (small) batch and decision files
in-lock exactly as the single verb does since X7-FIX-B, and its batch file is
also hashed pre-lock as a fail-fast.
"""
from __future__ import annotations

import hashlib
import json
import logging

from .. import views
from . import auth
from . import events
from . import db_errors
from . import oversight_policy
from .errors import Refused
from .store_create import CreateMixin

MAX_OPS = 500
_OPS = {
    "create": {"op", "item"},
    "edit": {"op", "key", "fields"},
    "legacy_state": {"op", "key", "state", "note"},
    "add_evidence": {"op", "key", "kind", "ref", "repo"},
    "close_on_decision": {"op", "key"},
    "cancel": {"op", "key", "reason"},
    "priority": {"op", "key", "priority"},
    "rehome": {"op", "key", "new_project", "host"},
    "set_kind": {"op", "key", "kind"},
    "add_dep": {"op", "key", "dep"},
    "remove_dep": {"op", "key", "dep"},
}
_MALFORMED = (TypeError, ValueError, AttributeError, KeyError,
              *db_errors.PROGRAMMING)
#: KEEPER-PROJECT-SCOPED-L1-APPLY: the only ops a granted l1 principal may send.
#: rehome, set_kind and the dependency ops are router-only; role, token,
#: principal, permission and grant changes are no batch op at all.
GRANT_OPS = frozenset({"create", "edit", "cancel", "priority", "add_evidence",
                       "close_on_decision", "legacy_state"})
#: the key-valued fields of a create item / an edit, beyond ``depends_on``.
_KEY_FIELDS = ("under", "corrects", "fixes")
#: ops that change a key's state or epoch (evidence after them is verified in-lock).
_MOVES = ("create", "legacy_state", "cancel", "close_on_decision", "rehome")


class OpBatch:
    """What a batch in flight records for the store's hooks."""

    def __init__(self):
        self.current = 0
        self.touched = {}        # op index -> keys its validation concerned
        self.allow_new = set()   # codes an op is expected to introduce
        self.strict = set()      # keys of ops that may introduce NO new code
        self.pre = {}            # (key, kind, ref json) -> (result, state, epoch)
        self.floors = {}         # key -> landing floor read before the lock (``_landing_floor``)

    def note(self, affected, allow_new):
        self.touched.setdefault(self.current, set()).update(affected or ())
        self.allow_new.update(allow_new or ())
        if not allow_new:
            self.strict.update(affected or ())

    def verified(self, item, kind, ref):
        """The pre-lock verification of this evidence, re-checked, or ``None``."""
        hit = self.pre.get((item["key"], kind, _ref_json(ref)))
        if hit is None:
            return None
        result, state, epoch = hit
        if item["state"] != state or int(item["epoch"]) != epoch:
            raise Refused("conflict",
                          f"{item['key']} changed under the transaction")
        return result


def _ref_json(ref):
    return events.canonical(ref or {})


def _op_key(op):
    if not isinstance(op, dict):
        return "-"
    if op.get("op") == "create":
        item = op.get("item")
        item = item[0] if isinstance(item, list) and item else item
        if isinstance(item, dict) and item.get("project") and item.get("id"):
            return f"{item['project']}:{item['id']}"
        return "-"
    return str(op.get("key") or "-")


def _fail(index, op, exc):
    name = op.get("op") if isinstance(op, dict) else "-"
    return Refused(exc.code, f"op {index + 1} {name} {_op_key(op)}: "
                             f"{exc.code} {exc.msg}")


def _raise_refusals(refusals):
    """Keep the first refusal's API status and report each numbered operation."""
    if refusals:
        raise Refused(refusals[0].code, "\n".join(exc.msg for exc in refusals)) from None


class OpsMixin:
    """The ``apply_ops`` verb (router; a narrow ``oversight`` grant too)."""

    def apply_ops(self, principal, ops, batch_ref=None, base_seq=None,
                  dry_run=False, batch_name=None):
        return self._run(principal, "apply_ops", None,
                         lambda now: self._apply_ops_audited(
                             principal, ops, batch_ref, now,
                             base_seq=base_seq, dry_run=dry_run,
                             batch_name=batch_name))

    def _apply_ops_audited(self, principal, ops, batch_ref, now, base_seq=None,
                           dry_run=False, batch_name=None):
        """Run one batch; an oversight refusal is recorded after the rollback.

        ``_run`` records every oversight refusal at the VERB seam, so this path
        marks the denial it already wrote with ``_oversight_denied_written``:
        the batch row carries the op/finding context, the seam row would not.

        A dry run writes no APPLIED row (its ops roll back with the batch), but
        a refusal still records its denial exactly like a real call: the denied
        ``oversight_ops`` row and the ``oversight-guard`` alarm are written
        after the rollback, so a denied probe is never invisible.
        """
        oversight = principal.role == "oversight"
        self._oversight_fail = None
        self._oversight_ops = list(ops) if isinstance(ops, list) else []
        try:
            return self._apply_ops(principal, ops, batch_ref, now,
                                   base_seq=base_seq, dry_run=dry_run,
                                   batch_name=batch_name)
        except Refused as exc:
            if oversight:
                # May raise ``oversight:rate_limited`` instead: once the denied
                # cap is reached the refusal is reported, not recorded again.
                self._record_oversight_denied(principal, batch_ref, exc, now)
                self._oversight_denied_written = True
            raise

    # ----------------------------------------------------------- planning
    def _plan_ops(self, ops, batch_ref, principal=None):
        """Report every malformed op before executing or preparing any of them."""
        if not isinstance(ops, list) or not ops:
            raise Refused("validation", "ops must be a non-empty list")
        if len(ops) > MAX_OPS:
            raise Refused("validation", f"batch exceeds {MAX_OPS} ops")
        refusals = []
        for index, op in enumerate(ops):
            try:
                self._check_op_shape(op, batch_ref, principal)
            except Refused as exc:
                refusals.append(_fail(index, op, exc))
        _raise_refusals(refusals)

    @staticmethod
    def _check_op_shape(op, batch_ref, principal=None):
        oversight = getattr(principal, "role", None) == "oversight"
        if getattr(principal, "role", None) == "l1" and isinstance(op, dict) \
                and op.get("op") in _OPS and op["op"] not in GRANT_OPS:
            raise Refused("forbidden",
                          f"op {op['op']!r} is router-only; a granted l1 may send "
                          f"{sorted(GRANT_OPS)}")
        if not isinstance(op, dict):
            raise Refused("validation", "op must be a mapping")
        name = op.get("op")
        if not isinstance(name, str):
            # Malformed name (a list/dict/number): refuse as validation here so
            # no membership test below raises TypeError at the caller.
            raise Refused("validation", "op name must be text")
        if oversight and name == "remove_dep":
            # Shape-check it normally; the policy refuses it with dep_removal.
            pass
        elif oversight and name not in oversight_policy.OVERSIGHT_OPS:
            raise Refused("forbidden",
                          f"oversight:op_denied op {name!r} is not granted")
        if name not in _OPS:
            raise Refused("validation", f"unknown op {name!r}")
        allowed = _OPS[name]
        if oversight:
            allowed = allowed | {"reason", "finding"}
        extra = set(op) - allowed
        if extra:
            raise Refused("validation", f"unexpected fields {sorted(extra)}")
        if name == "create":
            item = op.get("item")
            items = item if isinstance(item, list) else [item]
            if not items or not all(isinstance(i, dict) for i in items):
                raise Refused("validation", "create needs item mapping(s)")
            return
        if not isinstance(op.get("key"), str):
            raise Refused("validation", f"{name} needs a key")
        if name == "priority":
            CreateMixin._checked_priority(op.get("priority"))
        if name == "set_kind" and not isinstance(op.get("kind"), str):
            raise Refused("validation", "set_kind needs a kind")
        if name in ("add_dep", "remove_dep") \
                and not isinstance(op.get("dep"), str):
            raise Refused("validation", f"{name} needs a dep")
        if name == "close_on_decision" and not isinstance(batch_ref, str):
            raise Refused("validation", "close_on_decision needs a batch_ref")

    def _prelock(self, ops, batch_ref, batch, now):
        """Slow I/O first; never takes the write lock."""
        moved = set()
        for index, op in enumerate(ops):
            name = op["op"]
            try:
                if name == "close_on_decision":
                    self._read_batch(batch_ref)
                    if (item := self._item(op["key"])) is not None:
                        batch.floors[item["key"]] = self._landing_floor(item)
                elif name == "add_evidence" and op["key"] not in moved:
                    self._prelock_evidence(op, batch, now)
            except Refused as exc:
                raise _fail(index, op, exc) from None
            if name in _MOVES:
                if name == "create":
                    items = op["item"] if isinstance(op["item"], list) \
                        else [op["item"]]
                    moved.update(f"{i.get('project')}:{i.get('id')}"
                                 for i in items)
                else:
                    moved.add(op["key"])

    def _prelock_evidence(self, op, batch, now):
        item = self._item(op["key"])
        if item is None or item["state"] not in ("claimed", "in_review"):
            return  # the in-lock op reports the real refusal
        ref = self._evidence_ref(op)
        result = self._verify_evidence(item, op["kind"], ref, now)
        batch.pre[(item["key"], op["kind"], _ref_json(ref))] = (
            result, item["state"], int(item["epoch"]))

    @staticmethod
    def _evidence_ref(op):
        ref = dict(op.get("ref") or {})
        if op.get("repo") is not None:
            ref["repo"] = op["repo"]
        return ref

    # ------------------------------------------------------------ applying
    def _deps_from_form(self, item, spec):
        """Compute new depends_on list from {'add': [...], 'remove': [...]} form."""
        if not isinstance(spec, dict) or set(spec) - {"add", "remove"} \
                or not set(spec) & {"add", "remove"}:
            raise Refused("validation",
                          "depends_on form takes only add/remove lists of keys")
        add_list = spec.get("add", [])
        remove_list = spec.get("remove", [])
        if not isinstance(add_list, list) or not isinstance(remove_list, list):
            raise Refused("validation",
                          "depends_on form takes only add/remove lists of keys")
        if not all(isinstance(x, str) for x in add_list) or not all(isinstance(x, str) for x in remove_list):
            raise Refused("validation",
                          "depends_on form takes only add/remove lists of keys")
        proj = item["project"]
        current = list(item.get("depends_on") or [])
        rem_set = {self._qualify(proj, d) for d in remove_list}
        new_deps = [d for d in current if d not in rem_set]
        for d in add_list:
            qd = self._qualify(proj, d)
            if qd not in new_deps:
                new_deps.append(qd)
        return new_deps

    def _edit_op(self, principal, key, fields, now):
        """Execute an edit op, expanding depends_on forms and tracking dropped deps."""
        has_deps = isinstance(fields, dict) and "depends_on" in fields
        deps_derived = has_deps and isinstance(fields["depends_on"], dict)
        old_deps = []
        if has_deps:
            item = self._get_or_refuse(key)
            old_deps = list(item.get("depends_on") or [])
            if deps_derived:
                fields = dict(fields, depends_on=self._deps_from_form(item, fields["depends_on"]))
        res = self._edit(principal, key, fields, now, deps_derived=deps_derived)
        if has_deps:
            after_item = self._item(key)
            new_deps_set = set(after_item.get("depends_on") or []) if after_item else set()
            dropped = sorted(set(old_deps) - new_deps_set)
            if dropped:
                res = dict(res, dropped_deps=dropped)
        return res

    def _run_op(self, principal, op, batch_ref, now):
        name = op["op"]
        key = self.resolve_key(op.get("key"))  # an alias made earlier in the batch
        if name == "create":
            item = op["item"]
            return self._create(principal, item if isinstance(item, list)
                                else [item], now, False)
        if name == "edit":
            fields = op["fields"]
            return self._edit_op(principal, key, fields, now)
        if name == "legacy_state":
            return self._set_legacy_state(principal, key, op.get("state"),
                                          op.get("note", ""), now)
        if name == "add_evidence":
            return self._router_evidence(principal, key, op.get("kind"),
                                         self._evidence_ref(op), now)
        if name == "close_on_decision":
            return self._close_on_decision(principal, key, batch_ref, now)
        if name == "priority":
            return self._priority(principal, key, op["priority"], now)
        if name == "set_kind":
            return self._set_kind(principal, key, op["kind"], now)
        if name == "rehome":
            return self._rehome(principal, key, op.get("new_project"),
                                op.get("host"), now)
        if name in ("add_dep", "remove_dep"):
            return self._dep_op(principal, name, key, op["dep"], now)
        return self._cancel(principal, key, op.get("reason", ""), now)

    def _dep_op(self, principal, name, key, dep, now):
        """``add_dep``/``remove_dep``: the item's CURRENT ``depends_on``, edited
        by delegating to ``_edit`` so authorisation, state, the graph
        validation and the ``item_defined`` event are exactly the edit's.

        A dep that is already there (``add_dep``) or not there (``remove_dep``)
        changes nothing: no write and no event, only a warning.  A dep naming a
        cancelled item is dropped by ``_edit`` (with its own warning), never
        refused; an unknown dep key still fails the graph validation.
        """
        item = self._get_or_refuse(key)
        current = list(item.get("depends_on") or [])
        target = self._qualify(item["project"], dep)
        if name == "remove_dep":
            if target not in current:
                return self._dep_noop(principal, item,
                                      [f"dependency {target} not present"])
            deps = [d for d in current if d != target]
        else:
            if target in current:
                return self._dep_noop(principal, item,
                                      [f"dependency {target} already present"])
            deps = current + [target]
        return self._edit(principal, key, {"depends_on": deps}, now, deps_derived=True)

    def _dep_noop(self, principal, item, warnings):
        """The answer for a dep op that would not change the graph.

        The item still must exist, be unlocked and be editable -- the checks
        ``_edit`` runs before it writes -- but nothing is written and no event
        is appended.
        """
        self._assert_unlocked(item)
        self._may_manage(principal, item["project"])
        if item["state"] != "open":
            raise Refused("bad_state",
                          f"{item['key']} is {item['state']}, not open")
        return {"key": item["key"], "warnings": warnings}

    def _check_base_seq(self, ops, base_seq):
        """Refuse with conflict if any key touched by an op has events newer than base_seq.

        Checks all op kinds that oversight can send: edit, cancel, priority, add_dep.
        Create ops are excluded (they reference new keys with no prior events).
        """
        check_keys = []
        seen = set()
        for op in ops:
            op_name = op.get("op")
            # Check all ops that oversight can send (edit, cancel, priority, add_dep)
            # Create is excluded as it references new keys
            if op_name in ("edit", "cancel", "priority", "add_dep"):
                k = op.get("key")
                if k and k not in seen:
                    seen.add(k)
                    check_keys.append(k)
        if not check_keys:
            return
        stale = []
        for k in check_keys:
            row = self.conn.execute(
                "SELECT 1 FROM events WHERE key=? AND seq>? LIMIT 1",
                (k, base_seq)).fetchone()
            if row is not None:
                stale.append(k)
        if stale:
            stale_str = ", ".join(stale)
            raise Refused("conflict",
                          f"base_seq {base_seq}: changed after base_seq: {stale_str}")

    def _apply_ops(self, principal, ops, batch_ref, now, base_seq=None,
                   dry_run=False, batch_name=None):
        oversight = principal.role == "oversight"
        if oversight:
            if not isinstance(batch_ref, str) or not batch_ref.strip():
                raise Refused("validation",
                              "oversight:batch_ref_required batch_ref is required")
            # build-L1 LOW: batch_ref bounded + guarded like reason/finding
            from .store_oversight import OversightMixin, _REASON_CAP
            batch_ref = OversightMixin._oversight_text("batch_ref", batch_ref, _REASON_CAP)
        granted = None
        if principal.role == "l1":
            granted = self._grant_projects(principal.name)
            if not granted:
                raise Refused("forbidden", f"role 'l1' may not do this: "
                              f"{principal.name} holds no apply grant")
        else:
            self._require_role(principal, "router", "oversight")
        if base_seq is not None:
            if isinstance(base_seq, bool) or not isinstance(base_seq, int) \
                    or base_seq < 0:
                raise Refused("validation",
                              "base_seq must be a non-negative integer")
        if dry_run is not None and not isinstance(dry_run, bool):
            raise Refused("validation", "dry_run must be a boolean")
        dry_run = bool(dry_run)
        self._plan_ops(ops, batch_ref, principal)
        metas = [{} for _ in ops]
        if oversight:
            kept = []
            for index, op in enumerate(ops):
                metas[index] = self._oversight_meta(op, index)
                kept.append({name: value for name, value in op.items()
                             if name not in ("reason", "finding")})
            ops = kept
        self._oversight_meta_list = metas
        ops = [dict(op, key=self.resolve_key(op["key"])) if "key" in op else op
               for op in ops]
        if oversight:
            self._oversight_budget(principal, now)
            self._oversight_gate(principal, ops)
        if granted is not None:
            self._grant_gate(principal, ops)
        batch = OpBatch()
        self._prelock(ops, batch_ref, batch, now)
        self.conn.execute("BEGIN IMMEDIATE")
        self._batch = batch
        self._writing += 1
        try:
            if base_seq is not None:
                self._check_base_seq(ops, base_seq)
            # Re-check token inside the write transaction to close mint/revoke race
            # (build-L1 LOW: token check inside BEGIN IMMEDIATE)
            if oversight:
                self._check_oversight_principal(principal, "apply_ops", None, now)
            before = self._all_items()
            if oversight:
                self._oversight_gate(principal, ops, before)
            if granted is not None:
                granted = self._grant_gate(principal, ops)   # re-read in the lock
            results = self._execute_ops(principal, ops, batch_ref, now, batch, metas, dry_run)
            self._batch = None
            self._final_validation(before, ops, batch)
            if dry_run:
                self.conn.execute("ROLLBACK")
                return {"applied": len(results), "results": results,
                        "dry_run": True}
            if granted is not None:
                self._report_granted_batch(principal, ops, batch_ref, batch_name,
                                           granted, now)
            self.conn.execute("COMMIT")
        except BaseException:
            if self.conn.in_transaction:
                self.conn.execute("ROLLBACK")
            raise
        finally:
            self._batch = None
            self._writing -= 1
            self._item_cache.bump()
        return {"applied": len(results), "results": results}

    def _execute_ops(self, principal, ops, batch_ref, now, batch, metas, dry_run):
        """Collect independent op refusals while preserving the atomic outer rollback."""
        oversight = principal.role == "oversight"
        collect = len(ops) > 1 and not oversight
        audit = oversight and not dry_run
        results, refusals = [], []
        for index, op in enumerate(ops):
            batch.current = index
            if audit:
                before_seq = self.conn.execute(
                    "SELECT COALESCE(MAX(seq), 0) FROM events").fetchone()[0]
            if collect:
                self.conn.execute("SAVEPOINT keeper_batch_op")
            try:
                results.append(self._guarded_op(principal, index, op, batch_ref, now))
            except Refused as exc:
                if not collect:
                    raise
                self.conn.execute("ROLLBACK TO SAVEPOINT keeper_batch_op")
                self._item_cache.bump()
                refusals.append(exc)
            if collect:
                self.conn.execute("RELEASE SAVEPOINT keeper_batch_op")
            if audit:
                self._record_oversight_applied(principal, batch_ref, index, op,
                                               metas[index], before_seq, now)
        _raise_refusals(refusals)
        return results

    def _oversight_gate(self, principal, ops, items=None):
        """The one policy check, run pre-lock and again in-lock."""
        graph = self._all_items() if items is None else items
        items_by_key = {item["key"]: item for item in graph}
        for verdict in oversight_policy.check_batch(
                items_by_key, ops, principal.projects,
                normalize_create=lambda raw: self._normalise_create(raw, principal)):
            self._oversight_fail = {
                "index": verdict.index, "op": ops[verdict.index],
                "key": None if verdict.key == "-" else verdict.key,
                "reason": verdict.reason,
                "finding": self._oversight_meta_list[verdict.index].get(
                    "finding", ""),
                "input_reason": self._oversight_meta_list[verdict.index].get(
                    "reason", "")}
            raise _fail(verdict.index, ops[verdict.index],
                        Refused(verdict.code, verdict.message))

    def _guarded_op(self, principal, index, op, batch_ref, now):
        try:
            if principal.role == "l1":
                # The gate admitted this op for the granted projects alone, so it
                # runs under the router's checks (the single verbs' own state and
                # graph rules still apply); events keep the l1 name and role and
                # the grant bounds what a verb writes beyond its named key.
                principal = auth.ScopedPrincipal(
                    principal.name, "router", principal.projects, principal.family,
                    audit_role="l1",
                    granted=frozenset(self._grant_projects(principal.name)))
            return self._run_op(principal, op, batch_ref, now)
        except Refused as exc:
            if principal.role == "oversight":
                self._oversight_fail = {
                    "index": index, "op": op,
                    "key": None,
                    "reason": self._reason_from_msg(exc.msg),
                    "finding": self._oversight_meta_list[index].get(
                        "finding", ""),
                    "input_reason": self._oversight_meta_list[index].get(
                        "reason", "")}
            raise _fail(index, op, exc) from None
        except db_errors.INTEGRITY as exc:
            raise _fail(index, op, Refused(
                "conflict", "keeper data conflicts with this request")) from exc
        except _MALFORMED as exc:
            logging.getLogger("plangraph.keeper").exception(
                "malformed input for apply_ops op %s %s", index + 1, op.get("op"))
            raise _fail(index, op, Refused(
                "validation", "malformed input")) from exc

    def _final_validation(self, before, ops, batch):
        """Whole-graph validation ONCE over the final graph."""
        touched = set().union(*batch.touched.values()) if batch.touched else set()
        try:
            self._validate_change(self._all_items(), before, affected=touched,
                                  allow_new=batch.allow_new)
            self._refuse_strict_allow_new(before, batch)
        except Refused as exc:
            # For cycles, attribute the final contributing op, not the first
            # item mentioned by the whole-graph diagnostic.
            owner = next((i for i, keys in sorted(batch.touched.items(),
                                                  reverse=exc.code == "cycle")
                          if any(k in exc.msg for k in keys)), None)
            if owner is None:
                raise Refused(exc.code, f"op - validate: {exc.code} "
                                        f"{exc.msg}") from None
            raise _fail(owner, ops[owner], exc) from None

    def _refuse_strict_allow_new(self, before, batch):
        """``allow_new`` (a cancel's ``depends_on_cancelled``) is batch-wide in
        ``_validate_change``; keep it from excusing an item that a create or edit
        op of the batch introduced, exactly as the single verbs would refuse it."""
        if not (batch.allow_new and batch.strict):
            return
        known = {(p["code"], p["key"]) for p in views.validate(before)}
        bad = [p for p in views.validate(self._all_items())
               if p["code"] in batch.allow_new and p["key"] in batch.strict
               and (p["code"], p["key"]) not in known]
        if bad:
            raise Refused("validation", "; ".join(
                f"{p['code']}:{p['key']}:{p['msg']}" for p in bad))

    # ------------------------------------------------- l1 apply grants
    def grant_apply(self, principal, name, project):
        """Router only: let the l1 principal *name* apply batches in *project*."""
        return self._run(principal, "grant_apply", None,
                         lambda now: self._set_grant(principal, name, project, True, now))

    def revoke_apply(self, principal, name, project):
        """Router only: take the grant of *project* from *name* away."""
        return self._run(principal, "revoke_apply", None,
                         lambda now: self._set_grant(principal, name, project, False, now))

    def _set_grant(self, principal, name, project, grant, now):
        self._require_role(principal, "router")
        for label, value in (("principal", name), ("project", project)):
            if not isinstance(value, str) or not value.strip() or ":" in value:
                raise Refused("validation", f"{label} must be a plain name")
        with self._write():
            row = self.conn.execute(
                "SELECT role FROM principals WHERE name=?", (name,)).fetchone()
            if row is None:
                raise Refused("not_found", f"no principal {name!r}")
            if row["role"] != "l1":
                raise Refused("validation",
                              f"{name} is role {row['role']!r}; only l1 takes a grant")
            self.conn.execute(
                "DELETE FROM apply_grants WHERE principal=? AND project=?",
                (name, project))
            if grant:
                self.conn.execute(
                    "INSERT INTO apply_grants(principal,project,granted_by,granted_at)"
                    " VALUES (?,?,?,?)",
                    (name, project, principal.name, self._iso(now)))
            self._append(principal, None, "apply_granted" if grant else "apply_revoked",
                         {"project": project, "principal": name}, now, recipient=name)
        return {"principal": name, "project": project,
                "granted" if grant else "revoked": True}

    def apply_grants(self, principal, name=None):
        """The grants: the router sees all (or one principal's), an l1 its own."""
        def work(_now):
            self._require_role(principal, "router", "l1")
            who = principal.name if principal.role == "l1" else name
            sql = ("SELECT principal,project,granted_by,granted_at"
                   " FROM apply_grants")
            rows = self.conn.execute(
                sql + (" WHERE principal=?" if who else "")
                + " ORDER BY principal,project", (who,) if who else ()).fetchall()
            return [dict(row) for row in rows]
        return self._run(principal, "apply_grants", None, work)

    def _grant_projects(self, name):
        return {row["project"] for row in self.conn.execute(
            "SELECT project FROM apply_grants WHERE principal=?", (name,))}

    def _key_project(self, key):
        """The project of a key that must name one; a bare id has none."""
        if not isinstance(key, str) or ":" not in key:
            raise Refused("forbidden", f"key {key!r} names no project, so no grant covers it")
        return key.split(":", 1)[0]

    def _op_keys(self, op):
        """Every key an op creates, edits, or points at, alias-resolved."""
        name = op["op"]
        if name != "create":
            # Resolved here, in the lock, exactly as ``_run_op`` resolves it: the
            # key checked is the key mutated even if a rehome landed meanwhile.
            target = self.resolve_key(op["key"])
            keys = [target]
            fields = op.get("fields") if name == "edit" else None
            if isinstance(fields, dict):
                # bare references qualify with the project of the RESOLVED target,
                # as the edit does with the stored item's project
                project = self._key_project(target)
                deps = fields.get("depends_on")
                if isinstance(deps, dict):
                    deps = list(deps.get("add") or []) + list(deps.get("remove") or [])
                keys += [self._qualify(project, d) for d in deps or ()
                         if isinstance(d, str)]
                keys += [self._qualify(project, fields[f]) for f in _KEY_FIELDS
                         if isinstance(fields.get(f), str)]
            return keys
        keys = []
        items = op["item"] if isinstance(op["item"], list) else [op["item"]]
        for item in items:
            project = item.get("project")
            if not isinstance(project, str) or not project:
                raise Refused("forbidden", "create item names no project, so no grant covers it")
            keys.append(f"{project}:{item.get('id')}")
            keys += [self._qualify(project, d) for d in item.get("depends_on") or ()
                     if isinstance(d, str)]
            keys += [self._qualify(project, item[f]) for f in _KEY_FIELDS
                     if isinstance(item.get(f), str) and item[f]]
        return keys

    def _grant_gate(self, principal, ops):
        """Refuse the whole batch at its first key outside the granted projects.

        Run before the slow pre-lock I/O and again in the lock, so a grant
        revoked in between is honoured.  Returns the granted projects.
        """
        granted = self._grant_projects(principal.name)
        if not granted:
            raise Refused("forbidden", f"{principal.name} holds no apply grant")
        for index, op in enumerate(ops):
            try:
                for key in self._op_keys(op):
                    project = self._key_project(key)
                    if project not in granted:
                        raise Refused(
                            "forbidden",
                            f"key {key} is outside the granted projects "
                            f"{sorted(granted)} of {principal.name}")
            except Refused as exc:
                raise _fail(index, op, exc) from None
        return granted

    def _report_granted_batch(self, principal, ops, batch_ref, batch_name,
                              granted, now):
        """One line per applied batch of a granted principal to the routing inbox:
        batch name, the source plan and its sha256 (from ``batch_ref``
        ``<source>@<sha256>``), the sha256 of the applied ops and their count --
        what the router reads for its D-id and reverts from."""
        source, _, digest = (batch_ref or "").rpartition("@")
        if not source:
            source, digest = digest, ""
        name = batch_name if isinstance(batch_name, str) else ""
        self._insert_message(**{
            "from": principal.name, "to": "routing", "trace_id": "", "key": "",
            "run_id": "", "attempt_n": 0, "ts": int(now * 1000),
            "ack_state": "pending", "posted_by": principal.name,
            "body": {"event": "granted_apply", "batch": name,
                     "batch_ref": batch_ref or "", "source": source,
                     "sha256": digest,
                     "ops_sha256": hashlib.sha256(
                         events.canonical(ops).encode("utf-8")).hexdigest(),
                     "ops": len(ops), "projects": sorted(granted)}})
