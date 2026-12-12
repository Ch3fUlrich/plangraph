"""Full task context on reads, stale-claim refusal on ``claim`` (TASK-CONTEXT-GUARD, D-3215).

This mixin adds, per item:

* ``dep_states`` / ``dependents``: every dependency and dependent with its
  state and, when terminal or replaced, why (cancel reason, ``corrected by``);
* ``linked_decisions``: D-ids cited in the item text or naming its key in the
  decisions log; ``superseded_premises`` maps a cited id to the row that
  retired it; ``newer_decisions`` lists rows naming the key that are newer
  than the item's premise (see :meth:`_watermark`) and not cited by it;
* ``last_activity``: the newest event (time, actor, type);
* ``work_exists``: ``Plan-Item`` commits on the default ref and open lanes
  (``None`` = unknown, e.g. no repo configured or git failed);
* ``stale``: ``None`` or the joined reasons (untouched > 7 days, superseded
  premise, newer decision, already merged).

``claim`` refuses an item with a merged ``Plan-Item`` commit or one a newer
decision names, unless ``force_stale`` carries a reason, which is recorded on
the ``claimed`` event.  A cancelled item or dependency is refused as before,
now with its cancel reason.  Unknown facts (no repo, git failure, no
decisions file) never refuse.  The guard reads git and the decisions log
before the write lock: both are outside the keeper, so no lock could hold
them still, and the state checks are repeated under the lock as before.
"""
from __future__ import annotations

import bisect
import json
import re
import time
from collections import deque
from contextlib import nullcontext
from concurrent.futures import ThreadPoolExecutor
from contextvars import copy_context
from functools import partial

from .. import views
from . import context_sources as src, timing
from .brief import ensure_cap, superseded_contract
from .errors import Refused
from .item_fields import CLOCK_PREMISE_FIELDS
from .evidence_decisions import decision_book, decisions_naming
from .evidence_types import valid_commit_ref
from .store_runs import merged_decision_delivery
from .schema import DEFINITION_EVENTS

__all__ = ["ContextMixin", "STALE_DAYS", "READY_GIT_LIMIT", "FORCE_STALE_MAX"]

STALE_DAYS = 7
_CLAIM_INDEX_WORKERS = 4
_MERGE_REFRESH_WORKERS = 4
#: Legacy public constant; ready now checks every row through the shared index.
READY_GIT_LIMIT = 25
FORCE_STALE_MAX = 500
BRIEF_DECISIONS = 6
BRIEF_STALE_MAX = 240
_CLOCK_EVENTS = (
    f"SELECT seq, key, type, payload FROM events WHERE {DEFINITION_EVENTS}"
    " UNION ALL SELECT seq, key, type, payload FROM events WHERE type='premise_reconfirmed'"
)


def _read_warm_lanes(git, project, key, head):
    cache = {}
    try:
        src.open_lanes(git, project, key, cache=cache, head=head, fresh=False)
    except Exception as exc:
        return cache, exc
    return cache, None


def _payload(raw):
    if isinstance(raw, dict):
        return raw
    try:
        value = json.loads(raw or "{}")
    except (TypeError, ValueError):
        return {}
    return value if isinstance(value, dict) else {}


def _clip(text, limit):
    return text if len(text) <= limit else text[:limit - 1] + "\u2026"


def _num(did):
    return int(did.split("-", 1)[1])


def _graph(index):
    """``(dependents, corrected_by)`` maps over the whole graph, one pass."""
    dependents, corrected = {}, {}
    for other in index.values():
        for dep in other.get("depends_on") or []:
            dependents.setdefault(dep, []).append(other["key"])
        if other.get("corrects"):
            corrected.setdefault(other["corrects"], []).append(other["key"])
    return dependents, corrected


class _ClockReader:
    """Replays definition events into the shared decision clock's premise facts.

    Per item it keeps the last recorded description, the D-ids a migrated description
    carried over from its note, and the anchor: the seq of its creation or of its last
    *recorded* premise change, along with the initial note citations and confirmation floor.
    A rehome inherits those from ``rehomed_from``. Evidence is
    read only where an event records a value: a creation's description, the ``after`` side of
    an audit pair that differs from its ``before``, a top-level description (a recorded null
    clears it) that differs from the last recorded one, and the criteria ledger row of the
    event's seq and key. A ``fields`` entry alone, operational notes and metadata prove no change. A
    migrated description moves neither anchor nor clock, and its carried ids stay out of a
    later description edit until that edit drops them.
    """

    def __init__(self, amendments):
        self.amendments = amendments
        self.description, self.anchor, self.carried = {}, {}, {}
        self.notes, self.reconfirmed = {}, {}

    def read(self, kind, key, seq, payload):
        """The D-id numbers one event's recorded premise changes publish."""
        if kind == "premise_reconfirmed":
            for did in src.decision_ids(payload.get("decision")):
                self.reconfirmed[key] = max(self.reconfirmed.get(key, -1), _num(did))
            return []
        if kind == "item_created":
            origin = payload.get("rehomed_from")
            text = payload.get("description")
            self.description[key] = text if isinstance(text, str) else ""
            if origin:
                self.carried[key] = set(self.carried.get(origin, ()))
                if origin in self.anchor:
                    self.anchor[key] = self.anchor[origin]
                if origin in self.notes:
                    self.notes[key] = self.notes[origin]
                if origin in self.reconfirmed:
                    self.reconfirmed[key] = self.reconfirmed[origin]
                return []
            self.anchor[key] = seq
            notes = src.decision_ids(payload.get("premise_note"))
            if notes:
                self.notes[key] = notes
            return [_num(did) for did in src.decision_ids(text) + notes]
        if payload.get("migrated"):
            text = payload.get("description")
            if isinstance(text, str):
                self.description[key] = text
                self.carried.setdefault(key, set()).update(src.decision_ids(text))
            return []
        changes = self._changes(key, seq, payload)
        if changes:
            self.anchor[key] = seq
        found = set()
        for name, after in changes:
            ids = set(src.decision_ids(after))
            if name == "description":
                self.description[key] = after
                carried = self.carried.get(key, set())
                found |= ids - carried
                self.carried[key] = carried & ids
            else:
                found |= ids
        return [_num(did) for did in found]

    def _changes(self, key, seq, payload):
        """``[(field, new text)]`` the event records as an actual change."""
        before, after = payload.get("before"), payload.get("after")
        pair = isinstance(before, dict) and isinstance(after, dict)
        out = {}
        covered = [n for n in CLOCK_PREMISE_FIELDS if pair and n in before and n in after]
        for name in covered:
            old, new = before[name] or "", after[name] or ""
            if isinstance(old, str) and isinstance(new, str) and old != new:
                out[name] = new
        if "description" in payload and "description" not in covered:
            text = payload["description"] or ""
            if isinstance(text, str):
                if key not in self.description:
                    self.description[key] = text          # no earlier value to compare with
                elif self.description[key] != text:
                    out["description"] = text
        if "done_criteria" not in covered:
            row = self.amendments.get(seq)
            if row and row[0] == key and (row[1] or "") != (row[2] or ""):
                out["done_criteria"] = row[2] or ""
        return list(out.items())


class ContextMixin:
    """Task-context reads and the stale-claim guard."""

    # ------------------------------------------------------------ inputs
    def _inputs(self, index, *, fresh=False):
        """Per-request shared inputs: decision rows, retirements, graph, clock."""
        return {"book": src.decision_book(self._adapter("decisions"), fresh=fresh),
                "graph": _graph(index), "clock": self._decision_clock()}

    def _last_activity_map(self):
        out = {}
        for row in self.conn.execute(
                "SELECT e.key, e.ts, e.actor, e.type FROM events e JOIN"
                " (SELECT key, MAX(seq) AS m FROM events WHERE key IS NOT NULL"
                " GROUP BY key) x ON e.seq = x.m"):
            out[row["key"]] = {"at": row["ts"], "actor": row["actor"],
                               "type": row["type"]}
        return out

    def _last_activity(self, key):
        row = self.conn.execute(
            "SELECT ts, actor, type FROM events WHERE key=? ORDER BY seq DESC"
            " LIMIT 1", (key,)).fetchone()
        return ({"at": row["ts"], "actor": row["actor"], "type": row["type"]}
                if row else None)

    def _reasons(self, keys):
        """``key -> cancel reason`` for the cancelled items among *keys*."""
        keys = sorted(set(keys))
        out = {}
        if not keys:
            return out
        marks = ",".join("?" * len(keys))
        for row in self.conn.execute(      # one query; ascending, so newest wins
                f"SELECT key, payload FROM events WHERE type='cancelled' AND key IN ({marks}) ORDER BY seq", keys):
            out[row["key"]] = _payload(row["payload"]).get("reason") or "cancelled"
        return out

    def _decision_clock(self):
        """Replay the shared definition watermark and each item's confirmation floor.

        ``marks[i]`` is the highest D-id a recorded premise value introduced up to
        ``seqs[i]`` (see :class:`_ClockReader`); ``last`` maps a key to the seq of its
        creation or last recorded premise change, inherited on a rehome.  Rebuilt
        whenever the (count, max, sum of seq) of definition or confirmation events changes.
        """
        row = self.conn.execute(
            "SELECT COUNT(*) AS n, MAX(seq) AS m, COALESCE(SUM(seq), 0) AS s"
            f" FROM ({_CLOCK_EVENTS}) AS clock_events").fetchone()
        stamp = (row["n"], row["m"], row["s"])
        clock = self._ctx_clock_box.get("clock")
        if clock is not None and clock["stamp"] == stamp:
            return clock
        clock = {"seqs": [], "marks": [], "last": {}, "stamp": stamp}
        reader = _ClockReader({
            row["seq"]: (row["key"], row["original_text"], row["new_text"])
            for row in self.conn.execute(
                "SELECT seq, key, original_text, new_text FROM criteria_amendments")})
        mark = -1
        for row in self.conn.execute(f"{_CLOCK_EVENTS} ORDER BY seq"):
            ids = reader.read(row["type"], row["key"], row["seq"], _payload(row["payload"]))
            if row["type"] == "premise_reconfirmed":
                continue
            if ids:
                mark = max(mark, *ids)
            clock["seqs"].append(row["seq"])
            clock["marks"].append(mark)
        clock["last"] = reader.anchor
        clock["carried"] = reader.carried
        clock["notes"] = reader.notes
        clock["reconfirmed"] = reader.reconfirmed
        self._ctx_clock_box["clock"] = clock
        return clock

    def _watermark(self, item, clock, cited):
        """The newest decision the item's premise knew of, as a number.

        The highest D-id cited in the item's premise; failing that, the decision
        clock at its creation or last recorded premise change (the highest D-id
        any premise value had introduced by then).  ``None`` = unknown, which never refuses.
        """
        if cited:
            return _num(cited[-1])
        seq = clock["last"].get(item["key"])
        if seq is None:
            return None
        mark = clock["marks"][bisect.bisect_right(clock["seqs"], seq) - 1]
        return mark if mark >= 0 else None

    def _premise_context(self, item, inputs):
        """Apply the same per-item premise and confirmation evidence to reads and claims."""
        key = item["key"]
        book, clock = inputs["book"], inputs["clock"]
        naming = src.decisions_naming(book, key)
        premise_names = src.decisions_naming(book, key, premise_only=True)
        textual = src.decision_ids(*(item.get(name) for name in CLOCK_PREMISE_FIELDS))
        direct = set(src.decision_ids(item.get("title"), item.get("done_criteria")))
        direct.update(set(src.decision_ids(item.get("description")))
                      - clock["carried"].get(key, set()))
        direct.update(clock["notes"].get(key, ()))
        # Source is provenance when the recorded decision actually binds this item.
        direct.update(did for did in src.decision_ids(item.get("source")) if did in naming)
        cited = sorted(direct, key=_num)
        mark = self._watermark(item, clock, cited)
        confirmed = clock["reconfirmed"].get(key)
        floor = max((value for value in (mark, confirmed) if value is not None), default=None)
        ctx = {
            "linked_decisions": sorted(set(textual) | set(naming) | direct
                                       | set(src.decision_ids(item.get("note"))), key=_num),
            "superseded_premises": {
                old: new for old in cited if (new := book["superseded"].get(old))
                and new not in direct and (confirmed is None or _num(new) > confirmed)},
            "newer_decisions": [d for d in premise_names if floor is not None and _num(d) > floor],
        }
        retired_by = book["retired_items"].get(key)
        if contract := (f"item superseded by {retired_by}" if retired_by else superseded_contract(item)):
            ctx["superseded_contract"] = contract
        return ctx

    def _work(self, item, fetch, fresh_lanes=False):
        gitad = self._adapter("git")
        with timing.outside_request_lock():
            commits = src.plan_item_commits(gitad, item["project"], item["key"], fetch=fetch)
            closed = []
            lanes = src.open_lanes(gitad, item["project"], item["key"], fresh_lanes, closed=closed)
        return {"commits": commits, "lanes": lanes,
                **({"closed_pr_lanes": closed} if closed else {})}

    # ----------------------------------------------------------- context
    def _task_context(self, item, index, *, inputs=None, activity=None,
                      git=True, fetch=False, fresh_lanes=False):
        key = item["key"]
        inputs = inputs or self._inputs(index)
        dependents_map, corrected = inputs["graph"]
        dependents = sorted(dependents_map.get(key, []))
        deps = list(item.get("depends_on") or [])
        reasons = self._reasons([k for k in deps + dependents
                                 if index.get(k, {}).get("state") == "cancelled"])

        def entry(k):
            why = reasons.get(k)
            if corrected.get(k):
                why = (why + "; " if why else "") + "corrected by " + \
                    ",".join(sorted(corrected[k]))
            return {"key": k, "state": index.get(k, {}).get("state"), "reason": why}

        ctx = {
            "dep_states": [entry(k) for k in deps],
            "dependents": [entry(k) for k in dependents],
            "corrected_by": sorted(corrected.get(key, [])),
            **self._premise_context(item, inputs),
            "last_activity": (activity.get(key) if activity is not None
                              else self._last_activity(key)),
            "work_exists": (self._work(item, fetch, fresh_lanes) if git
                            else {"commits": None, "lanes": None}),
        }
        ctx["stale"] = self._stale_reason(item, ctx)
        return ctx

    def _stale_reason(self, item, ctx):
        why = [ctx["superseded_contract"]] if ctx.get("superseded_contract") else []
        last = ctx.get("last_activity") or {}
        at = self._parse_iso(last.get("at")) if last.get("at") else None
        if at is not None and item.get("state") not in views.TERMINAL:
            days = int((self.now() - at.timestamp()) // 86400)
            if days > STALE_DAYS:
                why.append(f"untouched {days}d")
        why += [f"premise {old} superseded by {new}" for old, new in sorted(ctx["superseded_premises"].items())]
        if ctx["newer_decisions"]:
            why.append("newer decision " + ",".join(ctx["newer_decisions"])
                       + " names it; re-confirm the premise")
        commits = (ctx.get("work_exists") or {}).get("commits")
        if commits and item.get("state") not in views.TERMINAL:
            why.append(f"already merged {commits[0]['sha'][:8]}")
        return "; ".join(why) or None

    def _brief_context(self, brief, item, index):
        """Add ``decisions``/``merged``/``stale`` and re-cap: :func:`ensure_cap`
        only ever shortens description, done criteria and note."""
        ctx = self._task_context(item, index)
        commits = ctx["work_exists"]["commits"]
        if commits:
            brief["merged"] = commits[0]["sha"][:8] + (
                f" PR#{commits[0]['merge']['pr']}"
                if (commits[0].get("merge") or {}).get("pr") else "")
        if ctx["linked_decisions"]:      # newest few; show has them all
            brief["decisions"] = ",".join(ctx["linked_decisions"][-BRIEF_DECISIONS:])
        if ctx["stale"]:
            brief["stale"] = _clip(ctx["stale"], BRIEF_STALE_MAX)
        return ensure_cap(brief)

    # -------------------------------------------------------------- ready
    def _work_indexes(self, projects, *, fresh=False, shared=None):
        """Work indexes of every scanned repository.

        A fresh read (the claim guard) refreshes *projects* from origin, plus any other
        repository whose index is expired or never built; a recent one is served as built.
        The refreshes run in parallel under the claim deadline and are shared by concurrent claims.
        """
        git = self._adapter("git")
        scan = getattr(git, "scan_projects", None)
        names = {*projects, *(scan() if scan is not None else ())}
        if not fresh:
            return {name: src.work_index_cached(git, name) for name in sorted(names)}
        indexes = {} if shared is None else shared
        stale = {name for name in names - set(projects) if src.work_index_expired(git, name)}
        missing = tuple(sorted((set(projects) | stale) - indexes.keys()))
        if missing:
            indexes.update(timing.share_inflight(
                ("work indexes", id(git), missing), lambda: self._claim_work_indexes(git, missing),
                step=f"work index for {missing[0]}" if len(missing) == 1 else "work indexes"))
        return {name: indexes[name] if name in indexes else timing.share_inflight(
                    ("cached work", id(git), name), lambda name=name: src.work_index_cached(git, name),
                    step=f"work index for {name}")
                for name in sorted(names)}

    @staticmethod
    def _claim_work_indexes(git, names):
        groups = {}
        for name in names:
            repo, _ = src._repo_ref(git, name)
            groups.setdefault(repo, []).append(name)

        def load(group):
            return {name: timing.share_inflight(
                ("work", id(git), name),
                lambda: src.work_index(git, name, fresh=True),
                step=f"work index for {name}") for name in group}

        if len(groups) == 1:
            return load(next(iter(groups.values())))
        # Each group has its own checkout. Keep fetches for aliases of the
        # same checkout on one worker, and pass the claim deadline to each worker.
        with ThreadPoolExecutor(max_workers=_CLAIM_INDEX_WORKERS) as pool:
            jobs = [pool.submit(copy_context().run, load, group) for group in groups.values()]
            return {name: index for job in jobs for name, index in job.result().items()}

    @staticmethod
    def _indexed_trailer_work(indexes, key, project, *, trailers_only=False):
        """Commits naming the key: bare IDs stay local, qualified ones match across repositories.

        ``trailers_only`` keeps parsed Plan-Item trailers and drops merge-body matches.
        """
        # The deploy door filters before the commit limit; the claim path keeps its call as it was.
        work = (src.indexed_work(indexes[project], key, limit=None, trailers_only=True)
                if trailers_only else src.indexed_work(indexes[project], key))
        commits = {commit["sha"]: commit for commit in work["commits"] or ()}
        for name, index in indexes.items():
            if name == project or not index or index.get("origin_stale"):
                continue
            trailed = index.get("trailed", {})
            for commit in index["commits"].get(key, ()):
                if not trailers_only or key in trailed.get(commit["sha"], ()):
                    commits.setdefault(commit["sha"], commit)
        if commits:
            work["commits"] = list(commits.values())[:src.COMMIT_LIMIT]
        return work

    def _indexed_delivery(self, indexes, key, project, book):
        """The trailer commits, else a decision-only delivery."""
        work = self._indexed_trailer_work(indexes, key, project)
        if not work["commits"] and (proof := merged_decision_delivery(indexes, book, key, project)):
            work["commits"] = [proof]
        return work

    def _indexed_deliveries(self, items):
        """Resolve default-branch delivery in one shared index read for a set of items."""
        if not items:
            return {}
        with timing.outside_request_lock():
            indexes = self._work_indexes({item["project"] for item in items})
            book = src.decision_book(self._adapter("decisions"))
        return {item["key"]: self._indexed_delivery(indexes, item["key"], item["project"], book)["commits"]
                for item in items}

    def _add_decision_reconcile_rows(self, report):
        """Include decision-only merge candidates in the routing preview without applying a close."""
        warmed = self.__dict__.get("_warmed")
        with timing.outside_request_lock():
            book = src.decision_book(self._adapter("decisions"))
        if self.__dict__.get("_warmed") is not warmed:
            raise Refused("conflict", "merge index changed during the watched preview")
        indexes = {}
        for name in report["repos"]:
            if not self._warm(name):
                raise Refused("evidence_unverified", f"merge_index_not_warm: {name}")
            indexes[name] = warmed[name]
        if not book["rows"]:
            return
        listed = report["listed"]
        covered = {row["key"] for row in listed + report["would_close"]}
        for item in self._all_items():
            key, project = item["key"], item["project"]
            if (key in covered or item["state"] not in self.AUTO_STATES
                    or item["kind"] in ("goal", "operator_task")):
                continue
            if proof := merged_decision_delivery(indexes, book, key, project):
                listed.append({"key": key, "state": item["state"],
                               "reason": f"evidence_unverified: decision_merge_only: {proof['source']} {proof['sha']}"})
                report["merged_not_done"] += 1

    def _ready_items(self, project=None, n=10, owner=None, agent=False):
        """Candidate rows with shared claim facts and presentation status."""
        items = self._all_items()
        index = {it["key"]: it for it in items}
        states = {key: item["state"] for key, item in index.items()}
        trains = self._open_claim_trains()
        bases = {}

        def dependencies_ready(item):
            train = self._claim_train(item, states, trains)
            if train:
                bases[item["key"]] = train["base_sha"]
            return train is not False

        eff = views.effective_priorities(items)[0]
        rows = [views.with_effective(row, eff)
                for row in views.ready(items, project=project, owner=owner, agent=agent,
                                       dependencies_ready=dependencies_ready, eff=eff)]
        for row in rows:
            if row["key"] in bases:
                row["base_sha"] = bases[row["key"]]
        inputs, activity = self._inputs(index), self._last_activity_map()
        indexes = self._work_indexes({r["project"] for r in rows}) if rows else {}
        unknown_pr_sources = [name for name, entry in indexes.items()
                              if entry and entry.get("prs_unverified")]
        for row in rows:
            ctx = self._task_context(row, index, inputs=inputs,
                                     activity=activity, git=False)
            work_index = indexes[row["project"]]
            if work_index and work_index.get("stale"):
                verified = work_index.get("verified_at")
                row["work_index"] = {
                    "project": row["project"], "status": "stale",
                    "age_seconds": max(0, int(time.time() - verified)) if verified is not None else None,
                    "reason": work_index["reason"]}
            if work_index and work_index.get("refreshing"):
                row["work_index_note"] = {
                    "project": row["project"], "status": "refreshing",
                    "age_seconds": work_index["built_age_s"],
                    "reason": "work index built "
                              f"{work_index['built_age_s']}s ago, refresh running"}
            ctx["work_exists"] = self._indexed_delivery(indexes, row["key"], row["project"], inputs["book"])
            row["merged_on_default"] = bool(ctx["work_exists"]["commits"])
            prs = src.indexed_open_pulls(indexes, row["key"], row["project"])
            if prs:
                ctx["work_exists"]["prs"] = prs
            ctx["stale"] = self._stale_reason(row, ctx)
            row["context"] = ctx
            facts = (["malformed_key"] if src._split(row["key"])[0] is None
                     else self._claim_staleness(ctx))
            if prs and not row["merged_on_default"]:
                row["prs"] = prs
                row["state"] = "in_review"
                row["ready_status"] = "in_progress"
            elif facts or row["merged_on_default"]:
                row["reason"] = " | ".join(facts) if facts else "already merged on the default branch"
                row["ready_status"] = "needs_reconcile"
            elif row.get("work_index") or row["project"] in unknown_pr_sources:
                if not row.get("work_index"):
                    row["work_index"] = {
                        "project": row["project"], "status": "stale", "age_seconds": None,
                        "reason": "open PR inventory unavailable: " + row["project"]}
                row["ready_status"] = "unknown"
            else:
                row["ready_status"] = "ready"
        rows.sort(key=lambda r: (r["ready_status"] != "ready", -r["effective_priority"],
                                 r["context"]["stale"] is not None))
        # Keep the legacy internal all-rows view for context consumers.
        return rows if n is None else rows[:max(0, int(n))]

    def _ready_groups(self, project=None, n=10, owner=None, agent=False):
        rows = self._ready_items(project=project, n=None, owner=owner, agent=agent)
        groups = {"items": [], "needs_reconcile": [], "in_progress": [],
                  "unknown": [], "warnings": [], "merged_count": 0}
        for row in rows:
            groups["merged_count"] += int(row["merged_on_default"])
            warning = row.get("work_index") or row.get("work_index_note")
            if warning and not any(w["project"] == warning["project"]
                                   for w in groups["warnings"]):
                groups["warnings"].append(warning)
            group = "items" if row["ready_status"] == "ready" else row["ready_status"]
            groups[group].append(row)
        if n is not None:
            groups["items"] = groups["items"][:max(0, int(n))]
        return groups

    def _ready_text(self, project=None, n=10, owner=None, agent=False):
        from .fmt import ready_text
        groups = self._ready_groups(project=project, n=n, owner=owner, agent=agent)
        return ready_text(groups["items"], unblocks=views.unblocks(self._all_items()),
                          server_items=True, needs_reconcile=groups["needs_reconcile"],
                          in_progress=groups["in_progress"], unknown=groups["unknown"],
                          warnings=groups["warnings"], merged_count=groups["merged_count"])

    # -------------------------------------------------------------- claim
    def reconfirm(self, principal, key, decision):
        """Record a router's decision acknowledgement without editing the item."""
        def record(now):
            self._require_role(principal, "router")
            match = src._DID_RE.fullmatch(decision.strip()) if isinstance(decision, str) else None
            if match is None:
                raise Refused("validation", "decision must be a D-NNN id")
            did = f"D-{int(match[1])}"
            try:
                with timing.outside_request_lock():
                    book = src.decision_book(self._adapter("decisions"), fresh=True)
            except src.DecisionsUnreadable:
                raise Refused("bad_state", "cannot read decisions file") from None
            if did not in book["rows"]:
                raise Refused("not_found", f"no decision {did} in the decisions log")
            with self._write():
                item = self._get_or_refuse(key)
                if item["state"] in views.TERMINAL:
                    raise Refused("bad_state", f"{key} is {item['state']}")
                self._append(principal, key, "premise_reconfirmed", {"decision": did}, now)
            return {"key": key, "reconfirmed": did}
        return self._run(principal, "reconfirm", key, record)

    @staticmethod
    def _force_stale_reason(value):
        """``None`` or the stripped reason; anything else is a validation refusal."""
        if value is None:
            return None
        if not isinstance(value, str) or not value.strip():
            raise Refused("validation", "force_stale must be a non-empty reason string")
        if len(value.strip()) > FORCE_STALE_MAX:
            raise Refused("validation",
                          f"force_stale reason is over {FORCE_STALE_MAX} chars")
        return value.strip()

    def _claim_guard(self, item, reason, *, shared=None, stale_checks=True):
        """Refuse a stale claim with the facts, or return the override record."""
        if src._split(item["key"])[0] is None:
            raise Refused("bad_state", "malformed_key")
        reason = self._force_stale_reason(reason)
        project = item["project"]
        shared = {} if shared is None else shared
        with timing.outside_request_lock():
            indexes = self._work_indexes({project}, fresh=True, shared=shared.setdefault("indexes", {}))
        prs = src.indexed_open_pulls(indexes, item["key"], project)
        if not prs and reason is None:
            prs = src.indexed_open_pulls(indexes, item["key"], project, cached=True)
        if prs:
            raise Refused("bad_state", f"{item['key']} carried by "
                          + ", ".join(f"#{number}" for number in prs))
        unknown = [name for name, entry in indexes.items()
                   if name == project and entry and entry.get("prs_unverified")]  # own repo only
        if "clock" not in shared:
            shared["clock"] = self._decision_clock()
        timing.check_io_deadline("decision clock")
        try:
            if "book" not in shared:
                adapter = self._adapter("decisions")
                with timing.outside_request_lock():
                    shared["book"] = timing.share_inflight(
                        ("decisions", id(adapter)),
                        lambda: src.decision_book(adapter, fresh=True),
                        step="decision book",
                    )
        except src.DecisionsUnreadable:
            timing.check_io_deadline("decision book")
            path = getattr(self._adapter("decisions"), "_path", None)
            raise Refused("bad_state", f"cannot read decisions file: {path}") from None
        ctx = self._premise_context(item, shared)
        timing.check_io_deadline("task context")
        ctx["work_exists"] = self._indexed_delivery(indexes, item["key"], project, shared["book"])
        if not stale_checks:
            facts, commits = self._claim_premise_facts(ctx), ctx["work_exists"]["commits"]
            if commits:
                facts.append(f"already merged: {commits[0].get('source', 'Plan-Item commit')} {commits[0]['sha'][:8]}")
            override = self._stale_override(item["key"], reason, facts)
            if unknown:
                raise Refused("bad_state", "open PR inventory unavailable: " + ", ".join(unknown))
            return override
        facts = self._claim_staleness(ctx)
        work_index = indexes[project]
        if work_index is not None and work_index.get("stale"):
            facts.append("work index unverified: " + work_index["reason"])
        if unknown:
            facts.append("work index unverified: open PR inventory unavailable: " + ", ".join(unknown))
        return self._stale_override(item["key"], reason, facts)

    # ----------------------------------------------- automatic close: landing evidence
    #: The operator decision (a ``D-NNN`` row) that stands behind every automatic merge close;
    #: the keeper config sets it. It is recorded in the close evidence, never required to close.
    merge_close_decision = None

    def _warm_merge_candidates(self, git, project, index, candidates, previous):
        """Overlap adapter reads and apply their cache updates in candidate order."""
        refresh = timing.merge_refresh_timing()
        workers = _MERGE_REFRESH_WORKERS if refresh else 0
        executor = ThreadPoolExecutor(workers, thread_name_prefix="keeper-merge-io") if workers else nullcontext()
        pending = deque()
        head, lanes_cache = index.get("target"), self.__dict__["_lanes"]

        def submit(stage, read, *args, attempt=True):
            def timed_read():
                with refresh.stage(stage, attempt=attempt):
                    return read(*args)
            return pool.submit(copy_context().run, timed_read)

        def finish_next():
            landings, lanes, deploy = pending.popleft()
            try:
                landings()
                lane_records, error = lanes.result()
                lanes_cache.update(lane_records)
                if error is not None:
                    raise error
                if deploy is not None:
                    deploy()
            except BaseException:
                pending.clear()
                raise

        deploy_submit = partial(submit, "deploy_snapshot", attempt=False) if workers else None
        with executor as pool:
            try:
                for key, _ in candidates:
                    commits = timing.merge_stage_call("delivery_lookup", src.indexed_work, index, key, limit=None)["commits"]
                    if not commits:
                        continue
                    landing = timing.merge_stage_call("landing_warm", self._warm_landings, project, commits,
                                                      submit=submit if workers else None)
                    if workers:
                        lanes = submit("open_lanes", _read_warm_lanes, git, project, key, head)
                    else:
                        timing.merge_stage_call("open_lanes", src.open_lanes, git, project, key,
                                                cache=lanes_cache, head=head, fresh=False)
                    deploy = timing.merge_stage_call("deploy_snapshot", self._snapshot_deploy,
                                                     key, project, commits, previous.get((project, key)),
                                                     submit=deploy_submit)
                    if workers:
                        pending.append((landing, lanes, deploy))
                        # Queue ahead of a slow candidate while bounding speculative reads.
                        if len(pending) == 2 * workers:
                            finish_next()
            finally:
                while pending:
                    finish_next()

    def _decision_snapshot(self, keys):
        """The decisions the landing evidence reads, captured once: ``None`` when unreadable.

        ``{"book", "texts", "standing"}``: the decision book, the text of every row naming one of
        *keys*, and whether the standing decision exists. The scan takes it outside the keeper lock
        (the document may be read from origin); a frozen close reads this copy and never the file.
        """
        decisions = self._adapter("decisions")
        if decisions is None:
            return None
        snapshot = getattr(decisions, "snapshot", None)   # one read of the document serves every lookup below
        try:
            with snapshot() if callable(snapshot) else nullcontext():
                # Strict read: the plain book turns an unreadable source into an empty one.
                book = decision_book(decisions, fresh=True)
                texts = {did: decisions.text(did) for key in keys for did in decisions_naming(book, key)}
                standing = bool(decisions.has(self.merge_close_decision)) if self.merge_close_decision else None
        except Exception:  # noqa: BLE001 - an unreadable document proves and names nothing
            return None
        return {"book": book, "texts": texts, "standing": standing}

    def _snapshot_landing_decisions(self, candidates):
        self.__dict__["_landing_decisions"] = self._decision_snapshot([key for key, _ in candidates])

    def _landing_evidence(self, item, proofs, now):
        """Standing authority, pre-merge required checks and GO rows of an automatic close.

        A gap is a flag, never a refusal: the merge itself is the proved landing.
        """
        flags, landings, project = {}, [], self._merge_project(item)
        snapshot = (self.__dict__.get("_landing_decisions") if self.__dict__.get("_frozen_lanes")
                    else self._decision_snapshot([item["key"]]))
        decision = self.merge_close_decision
        authority = None
        if decision:
            known = bool(snapshot and snapshot["standing"])
            authority = {"decision": decision, "verified": known}
            if not known:
                flags["standing_authority_unverified"] = decision
        else:
            flags["standing_authority_missing"] = True
        unverified = []
        for proof in proofs:
            record = self._landing_for(project, proof["merge_sha"])
            checks = record["checks"] if record else None
            landings.append({"pr": proof["pr"], "merge_sha": proof["merge_sha"], "head": proof["head"],
                             "merged_at": record["merged_at"] if record else proof["merged_at"],
                             "checks": checks})
            if checks is None:
                unverified.append({"pr": proof["pr"], "detail": "forge_record_unavailable"})
            elif not checks["verified"]:
                unverified.append({"pr": proof["pr"], "detail": checks["detail"]})
        if unverified:
            flags["required_checks_unverified"] = unverified
        go_rows = self._landing_go_rows(item, proofs, snapshot)
        if snapshot is None:   # an unreadable decisions document is not a missing row
            flags["go_rows_unverified"] = True
        elif missing := [p["pr"] for p in proofs   # a lane merge's proof is its own D-row
                         if not p.get("lane_merge") and p["pr"] not in {row["pr"] for row in go_rows}]:
            flags["go_row_missing"] = {"prs": missing}
        return {"authority": authority, "landings": landings, "go_rows": go_rows, "flags": flags}

    def _landing_go_rows(self, item, proofs, snapshot):
        """``[{decision_id, pr}]``: the GO rows that name this item and bind a landed PR or head."""
        from .store_waiver import (_go_binding as go_binding, _go_leading_head as go_leading_head,
                                   _go_statement as go_statement, _names_item as names_item)

        projects, rows = {self._merge_project(item), item["project"]}, []   # a Merge-Repo item may be named by either
        for did in decisions_naming(snapshot["book"], item["key"]) if snapshot else ():
            statement = go_statement(snapshot["texts"].get(did))
            if statement is None or not names_item(statement, item["key"]):
                continue
            pr, head = next((b for b in (go_binding(statement, p) for p in sorted(projects)) if b[0]), (None, None))
            bound = go_leading_head(statement)
            # A row bound to a PR counts only for the PR that merged with exactly that head.
            rows += [{"decision_id": did, "pr": p["pr"]} for p in proofs
                     if (pr is not None and p["pr"] == pr and p["head"].startswith(head))
                     or (pr is None and bound and p["head"].startswith(bound.lower()))]
        return rows

    @staticmethod
    def _stale_override(key, reason, facts):
        if not facts:
            return None
        if reason is None:
            raise Refused("bad_state", f"{key} stale: " + " | ".join(facts)
                          + " (override: force_stale=<reason>, audited)")
        return {"reason": reason, "overrode": facts}

    @staticmethod
    def _claim_staleness(ctx):
        """Shared refusal facts for claim and ready; informational age is separate."""
        facts = ContextMixin._claim_premise_facts(ctx)
        commits, lanes = ctx["work_exists"]["commits"], ctx["work_exists"]["lanes"]
        if commits and (not lanes or commits[0].get("source")):
            head = commits[0]
            merge = head.get("merge") or {}
            facts.append(
                f"already merged: {head.get('source', 'Plan-Item commit')} {head['sha'][:8]} ({head['date']})"
                + (f" via PR #{merge['pr']}" if merge.get("pr") else "")
                + " is on the default branch; attach evidence/submit instead")
        return facts

    @staticmethod
    def _claim_premise_facts(ctx):
        facts = [ctx["superseded_contract"]] if ctx.get("superseded_contract") else []
        facts += [f"premise {old} superseded by {new}" for old, new in ctx["superseded_premises"].items()]
        if ctx["newer_decisions"]:
            facts.append("premise outdated: " + ",".join(ctx["newer_decisions"])
                         + " names this item after its definition; re-confirm"
                         " (edit the item to cite it) first")
        return facts

    def _not_open_facts(self, item, index):
        """Why a non-claimable item is not claimable, with reasons (for refusals)."""
        ctx_reasons = self._reasons([item["key"]] + [
            d for d in item.get("depends_on") or []
            if index.get(d, {}).get("state") == "cancelled"])
        bits = []
        if item["key"] in ctx_reasons:
            bits.append(f"cancelled: {ctx_reasons[item['key']]}")
        for dep in item.get("depends_on") or []:
            state = index.get(dep, {}).get("state")
            if state != "done":
                bits.append(f"dep {dep}={state}"
                            + (f" ({ctx_reasons[dep]})" if dep in ctx_reasons else ""))
        return "; ".join(bits)
