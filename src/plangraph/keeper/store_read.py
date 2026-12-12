"""Read verbs for :class:`plangraph.keeper.store.Store`.

Every read is a thin adapter over :mod:`plangraph.views` — the pure functions
are the single source of truth for graph maths (DRY).  Reads are audited like
writes, so "every attempt" in the contract includes a refused read.
"""
from __future__ import annotations

import json
from shlex import quote

from .. import views
from ..views_progress import progress
from . import auth, jev_report, timing, snapshot_filter
from .brief import build as _build_brief
from .errors import Refused
from .item_fields import MODEL_FIELDS, parse_choices, parse_kg_refs

_DONE = "done"
_ACTIVE = ("claimed", "in_review")
_OPEN_STATES = ("open", "claimed", "in_review")
_MERGED_KINDS = ("commit+ci", "commit")
_TS_TYPES = ("review_passed", "closed_on_decision", "answered", "item_created")


def _decode_models(value):
    if value is None:
        return None
    try:
        parsed = json.loads(value) if isinstance(value, str) else value
    except (ValueError, TypeError):
        return None
    return list(parsed) if isinstance(parsed, list) else None


def _decode_run_ids(value):
    if value is None:
        return []
    try:
        parsed = json.loads(value) if isinstance(value, str) else value
    except (ValueError, TypeError):
        return []
    return list(parsed) if isinstance(parsed, list) else []

_ACTIVITY_TYPES = ("item_created", "legacy_state_set", "closed_on_decision",
                   "answered", "cancelled", "claimed", "submitted", "review_passed",
                   "changes_requested")
_ACTIVITY_WINDOW_S = 31 * 86400
_ACTIVITY_CAP = 5000


class ReadMixin:
    """Read-only verbs; any authenticated principal may call them."""

    def ready(self, principal, project=None, n=10, owner=None, mine=False, agent=False):
        """D-953: ``mine`` = items owned by the caller; ``agent`` drops operator steps."""
        owner = principal.name if mine else owner
        return self._run(principal, "ready", None,
                         lambda now: self._ready_text(project=project, n=n,
                                                   owner=owner, agent=bool(agent)))

    def ready_data(self, principal, project=None, n=10, owner=None, agent=False, include_merged=False):
        """The JSON ready read: the groups plus ``unblocks``, built ONCE.

        The HTTP door used to call ``ready`` (a text build nobody read) and then
        ``_ready_groups`` again: the whole per-row context twice per request.
        """
        def build(now):
            groups = self._ready_groups(project=project, n=n, owner=owner, agent=bool(agent))
            if not include_merged:
                groups["needs_reconcile"] = [row for row in groups["needs_reconcile"]
                                             if not row.get("merged_on_default")]
            return {**groups, "unblocks": views.unblocks(self._all_items())}
        return self._run(principal, "ready", None, build)

    def close_pending(self, principal, project=None):
        """List active merged work with the last automatic close refusal and its next command."""
        def build(now):
            items = self._auto_merge_candidates(project, None, None)
            deliveries = self._indexed_deliveries(items)
            reasons = self._close_pending_reasons()
            rows = []
            for item in items:
                key = item["key"]
                if not deliveries[key]:
                    continue
                reason = reasons.get(key, "awaiting merge-close evaluation")
                command = f"plangraph merge-close --count --project {quote(item['project'])}"
                if "deploy_pending:" in reason:
                    command = f"pg evidence {quote(key)} --kind deploy --ref '<verified-deploy-json>'"
                elif reason.startswith(("coverage:", "same_family:", "family_unknown:",
                                        "evidence_unverified: NO-WITNESS ")):
                    command = f"pg review-missing --project {quote(item['project'])}"
                elif "checks" in reason or "CI " in reason:
                    latest = deliveries[key][0]
                    pr = latest.get("pr") or (latest.get("merge") or {}).get("pr")
                    if type(pr) is int:
                        command = f"gh pr checks {pr}"
                rows.append({"key": key, "reason": reason, "command": command,
                             "merged_on_default": True})
            return {"items": rows}
        return self._run(principal, "close_pending", None, build)

    def show(self, principal, key, brief=False):
        if brief:
            return self._run(principal, "show", key, lambda now: self._brief(key))
        return self._run(principal, "show", key, lambda now: self._show(key))

    def blocked(self, principal, project=None):
        return self._run(principal, "blocked", None,
                         lambda now: views.blocked(self._all_items(), project=project))

    def waves(self, principal):
        return self._run(principal, "waves", None,
                         lambda now: views.waves(self._all_items()))

    def critical_path(self, principal, project=None):
        return self._run(principal, "critical_path", None,
                         lambda now: views.critical_path(self._all_items(),
                                                         project=project))

    def percent(self, principal, by="estimate", project=None):
        return self._run(principal, "percent", None,
                         lambda now: views.percent_done(self._all_items(), by=by,
                                                        project=project))

    def progress(self, principal, project=None):
        """PROGRESS-PANEL: per-project / per-phase progress of the snapshot rows.

        The explicit project guard runs INSIDE ``_run`` (D-2458): an oversight
        token is re-checked and any refusal audited before the filter can
        answer, so an expired token reports ``oversight:token_expired`` with
        its denial row instead of a bare "not scoped" message.
        """
        return self._run(principal, "progress", None,
                         lambda now: self._progress_in(principal, project, now))

    def _progress_in(self, principal, project, now):
        if isinstance(principal, auth.OversightPrincipal) and project is not None:
            self._require_project(principal, project)
        return progress(self._snapshot(now)["items"], project=project)

    def whoami(self, principal):
        return self._run(principal, "whoami", None,
                         lambda now: {"name": principal.name, "role": principal.role,
                                      "projects": list(principal.projects or []),
                                      "family": principal.family})

    # -------------------------------------------------------------- show
    def _run_derived(self, key, item, evidence=None):
        """Read-time ``record_run`` fields plus done/reviewed/merged."""
        done_at, created_ts, reviewed = None, None, False
        for row in self.conn.execute(
                "SELECT type,ts FROM events WHERE key=? AND type IN"
                " ('review_passed','closed_on_decision','answered','item_created')"
                " ORDER BY seq", (key,)):
            if row["type"] == "item_created" and created_ts is None:
                created_ts = row["ts"]
            elif row["type"] == "review_passed":
                reviewed = True
                if done_at is None:
                    done_at = row["ts"]
            elif row["type"] in ("closed_on_decision", "answered") and done_at is None:
                done_at = row["ts"]
        rows = evidence if evidence is not None else self._evidence(key)
        merged = any(r.get("verified") and r.get("kind") in _MERGED_KINDS
                     for r in rows)
        created_at = item.get("created_at") or created_ts
        return {"writer_model": item.get("writer_model"),
                "seat_models": _decode_models(item.get("seat_models")),
                "run_ids": _decode_run_ids(item.get("run_ids")),
                "created_at": created_at, "done_at": done_at,
                "reviewed": reviewed, "merged": merged}

    def _show(self, key):
        item = self._get_or_refuse(key)
        index = self._item_neighborhood(item)
        deps = [{"key": dep, "state": index.get(dep, {}).get("state")}
                for dep in item["depends_on"]]
        unblocks = sorted(
            other["key"] for other in index.values()
            if key in other["depends_on"] and other["state"] not in views.TERMINAL)
        evidence = [{"kind": record["kind"], "verified": record["verified"],
                     "at": record["at"], "detail": record["detail"],
                     "ref": record["ref"]} for record in self._evidence(key)]
        reviews = [{"reviewer": v.get("reviewer"), "family": v.get("family")}
                   for v in self._round_verdicts(item)]
        attempts = [dict(row) for row in self.conn.execute(
            "SELECT n, exit_class, harness, model, started_at, ended_at,"
            " tokens_in, tokens_out, cost FROM attempts WHERE key=?"
            " ORDER BY n", (key,)).fetchall()]
        costs = [a["cost"] for a in attempts if a["cost"] is not None]
        attempt_cost = round(sum(costs), 6) if costs else None
        info = {
            "key": key, "title": item["title"],
            "description": item["description"], "host": item["host"],
            "wait": item.get("wait"),
            **{name: item.get(name) for name in MODEL_FIELDS},
            "choices": parse_choices(item.get("choices")),
            "kg_refs": parse_kg_refs(item.get("kg_refs")),
            "waits_on_operator": bool(item.get("operator"))
            and item.get("state") not in ("done", "cancelled"),
            "project": item["project"],
            "kind": item["kind"], "track": item["track"], "owner": item["owner"],
            "state": item["state"], "priority": item["priority"],
            "review_tier": item["review_tier"],
            "epoch": item["epoch"], "round": item["round"], "claimed_by": item["claimed_by"],
            "delegate": item["delegate"], "lease_until": item["lease_until"],
            "reviewer": item["reviewer"], "done_criteria": item["done_criteria"],
            "review_waiver": item.get("review_waiver"), "reviews": reviews,
            "attempts": attempts, "attempt_cost": attempt_cost,
            "corrects": item["corrects"], "fixes": item.get("fixes"),
            "fixed_by": sorted(o["key"] for o in index.values()
                               if o.get("fixes") == key),
            "depends_on": deps,
            "unblocks": unblocks, "evidence": evidence,
        }
        if item.get("design_ref"):
            info["design_ref"] = item["design_ref"]
        incidents = self._incidents_by_key(key).get(key)
        if incidents:
            info["incidents"] = incidents
        # RT-P1-JEV-SHADOW: the Jev shadow rows, only when the card has any, so
        # a card without them keeps its exact previous show output (the keys are
        # optional in the frozen Show schema).
        rows = self.jev_rows(key)
        if rows:
            info["jev_shadow"] = [jev_report.row_view(r) for r in rows]
            info["jev_agreement"] = jev_report.agreement_report(rows)["overall"]
        info.update(self._run_derived(key, item), **self._task_context(item, index, fresh_lanes=True))
        return info

    def _brief(self, key):
        """The short task brief: identity, state, requirements, latest note."""
        item = self._get_or_refuse(key)
        index = self._item_neighborhood(item)
        deps = [{"key": dep, "state": index.get(dep, {}).get("state")}
                for dep in item.get("depends_on") or []]
        return self._brief_context(_build_brief(item, deps), item, index)

    # ---------------------------------------------------------- snapshot
    def snapshot(self, principal, **filters):
        return self._run(principal, "snapshot", None,
                         lambda now: self._snapshot(now, **filters))

    def _snapshot_run_meta(self):
        """One grouped query for done/reviewed/created timestamps + merged."""
        created, done, reviewed = {}, {}, set()
        for row in self.conn.execute(
                "SELECT key,type,ts FROM events WHERE type IN"
                " ('review_passed','closed_on_decision','answered','item_created')"
                " ORDER BY seq"):
            if row["type"] == "item_created":
                created.setdefault(row["key"], row["ts"])
            elif row["type"] == "review_passed":
                reviewed.add(row["key"])
                done.setdefault(row["key"], row["ts"])
            else:
                done.setdefault(row["key"], row["ts"])
        merged = {row["key"] for row in self.conn.execute(
            "SELECT key FROM evidence WHERE verified!=0 AND kind IN"
            " ('commit+ci','commit') GROUP BY key")}
        return created, done, reviewed, merged

    @timing.measured("snapshot_timing")
    def _snapshot(self, now, **filters):
        return snapshot_filter.build(self, now, **filters)

    def _activity(self, now):
        """Compact ``events`` feed for the last 31 days, oldest first."""
        try:
            cutoff = self._iso(float(now) - _ACTIVITY_WINDOW_S)
            placeholders = ",".join("?" for _ in _ACTIVITY_TYPES)
            rows = self.conn.execute(
                "SELECT ts, key, type, actor, payload FROM events"
                f" WHERE type IN ({placeholders}) AND ts >= ?"
                " ORDER BY seq DESC LIMIT ?",
                (*_ACTIVITY_TYPES, cutoff, _ACTIVITY_CAP)).fetchall()
            out = []
            for row in reversed(list(rows)):
                try:
                    payload = json.loads(row["payload"] or "{}")
                except (ValueError, TypeError):
                    payload = {}
                if not isinstance(payload, dict):
                    payload = {}
                entry = {"ts": row["ts"], "key": row["key"],
                         "type": row["type"], "actor": row["actor"]}
                state = payload.get("state")
                if isinstance(state, str) and state:
                    entry["state"] = state
                if row["type"] == "cancelled":
                    reason = payload.get("reason")
                    if isinstance(reason, str) and reason:
                        entry["reason"] = reason[:120]
                out.append(entry)
            return out
        except Exception:  # noqa: BLE001 - snapshot never raises
            return []

    def _decision_text(self, items, now, evidence=None):
        """Map of decision id -> cell text for ids cited by item evidence."""
        try:
            wanted: list[str] = []
            seen: set[str] = set()
            for item in items:
                records = (evidence.get(item["key"], []) if evidence is not None
                           else self._evidence(item["key"]))
                for record in records:
                    if record.get("kind") != "decision":
                        continue
                    ref = record.get("ref") or {}
                    did = ref.get("id") if isinstance(ref, dict) else None
                    if isinstance(did, str) and did and did not in seen:
                        seen.add(did)
                        wanted.append(did)
            if not wanted or not items:
                return {}
            try:
                adapter = self._ctx(items[0], now).decisions
            except Exception:  # noqa: BLE001 - snapshot never raises
                return {}
            from . import context_sources
            return {did: value[:600] for did, value in
                    context_sources.decision_texts(adapter, wanted).items()}
        except Exception:  # noqa: BLE001 - snapshot never raises
            return {}

    # --------------------------------------------------------------- alerts
    def alerts(self, principal, project=None):
        return self._run(principal, "alerts", None,
                         lambda now: self._alerts(now, project))

    def _alerts(self, now, project):
        items = self._all_items()
        scope = [it for it in items
                 if project is None or it["project"] == project]
        keys = {it["key"] for it in scope}
        ready_keys = {it["key"] for it in views.ready(items, project=project)}
        in_flight = any(it["state"] in _ACTIVE for it in scope)
        goal_open = any(it["kind"] == "goal" and it["state"] not in views.TERMINAL
                        for it in scope)
        stalled = bool(scope) and not ready_keys and not in_flight and goal_open

        lease_expiring = []
        review_overdue = []
        for item in scope:
            if item["state"] == "claimed" and item["lease_until"]:
                due = self._parse_iso(item["lease_until"])
                if due is not None and due.timestamp() <= now + self.lease_warn_s:
                    lease_expiring.append({"key": item["key"],
                                           "claimed_by": item["claimed_by"],
                                           "lease_until": item["lease_until"]})
            if item["state"] == "in_review" and item["updated_at"]:
                since = self._parse_iso(item["updated_at"])
                if since is not None and now - since.timestamp() > self.review_overdue_s:
                    review_overdue.append(item["key"])
        findings, refusals, history = self._alert_rows(now, scope)
        review_missing = self._review_missing_counts.get(project)
        return {"lease_expiring": sorted(lease_expiring, key=lambda x: x["key"]),
                "review_overdue": sorted(review_overdue),
                "findings": findings, "refusals": refusals, "history": history,
                "stalled": stalled, "warnings": views.warnings(scope),
                **({"review_missing": review_missing} if review_missing is not None else {})}

    def _alert_rows(self, now, scope):
        """Findings and refusals that are wrong now, plus counts of what was left out.

        Reads only the ``alerts`` table (written when an alert is raised or
        cleared).  A row counts when it is open, its item is open, claimed or
        in_review and it was seen inside ``alert_window_s``; a refusal row is an
        alert from its second refusal.  Overdue alerts resolve when their review round ends. Nothing is deleted from the database.
        """
        state = {it["key"]: it["state"] for it in scope}
        cutoff = now - self.alert_window_s
        findings, hidden_findings = [], 0
        refusals, hidden_refusals = [], 0
        for row in self.conn.execute(
                "SELECT kind,key,code,msg,first_seen,last_seen,n,state"
                " FROM alerts ORDER BY id"):
            if row["key"] is not None and row["key"] not in state:
                continue
            when = self._parse_iso(row["last_seen"])
            current = (row["state"] == "open"
                       and state.get(row["key"], "open") in _OPEN_STATES
                       and (when is None or when.timestamp() >= cutoff))
            if row["kind"] == "finding":
                if current:
                    findings.append({"ts": row["first_seen"], "key": row["key"],
                                     "code": row["code"], "msg": row["msg"]})
                else:
                    hidden_findings += 1
            else:
                # A refusal older than the window no longer counts, whatever the row says.
                recent = sum(1 for t in self._refusal_times(row) if t >= cutoff)
                if recent < 2:
                    if row["n"] >= 2:
                        hidden_refusals += 1
                elif current:
                    refusals.append({"key": row["key"], "count": recent})
                else:
                    hidden_refusals += 1
        refusals.sort(key=lambda entry: entry["key"])
        return findings, refusals, {
            "window_s": self.alert_window_s,
            "findings": hidden_findings, "refusal_keys": hidden_refusals}

    # --------------------------------------------------------------- digest
    def digest(self, principal):
        return self._run(principal, "digest", None,
                         lambda now: self._digest(principal))

    def _digest(self, principal):
        self._require_role(principal, "router")
        items = self._all_items()
        counts = {}
        for item in items:
            bucket = counts.setdefault(item["project"],
                                       {"open": 0, "claimed": 0, "in_review": 0,
                                        "done": 0, "cancelled": 0})
            bucket[item["state"]] = bucket.get(item["state"], 0) + 1
        for name in counts:
            counts[name]["stalled"] = self._alerts(self.now(), name)["stalled"]
        levels = {str(n): 0 for n in range(10, -1, -1)}
        for item in items:
            if item["state"] == "open":
                levels[str(int(item.get("priority") or 0))] += 1
        week_ago = self._iso(self.now() - 7 * 86400)
        closed = self.conn.execute(
            "SELECT COUNT(DISTINCT e.key) FROM events e JOIN items i ON i.key=e.key"
            " WHERE e.type IN ('review_passed','closed_on_decision') AND e.ts >= ?"
            " AND i.kind='lane'", (week_ago,)).fetchone()[0]
        warning = ({"open": levels["10"], "lanes_closed_7d": int(closed)}
                   if levels["10"] > closed else None)
        done = sorted((it for it in items if it["state"] == _DONE),
                      key=lambda it: (it["updated_at"] or "", it["key"]))
        done = [{"key": it["key"], "title": it["title"],
                 "evidence_kinds": [r["kind"] for r in self._evidence(it["key"])]}
                for it in done[-10:]]
        waivers = []
        for it in items:
            if not it.get("review_waiver"):
                continue
            if it["state"] == _DONE:
                waivers.append({"key": it["key"],
                                "decision_id": it["review_waiver"]})
            elif it["state"] in ("claimed", "in_review"):
                waivers.append({"key": it["key"],
                                "decision_id": it["review_waiver"],
                                "state": it["state"]})
        waivers = sorted(waivers, key=lambda entry: entry["key"])
        return {"projects": counts, "done": done, "waivers": waivers,
                "priority_levels": levels, "level10_warning": warning,
                **({"review_missing": self._review_missing_counts.copy()} if self._review_missing_counts else {})}
