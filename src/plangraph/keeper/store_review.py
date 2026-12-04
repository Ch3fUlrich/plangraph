"""Review verbs for :class:`plangraph.keeper.store.Store`.

D-228 risk-tiered reviews: how many passing verdicts ``done`` needs depends on
the item's ``review_tier``, which the router (or L1, through the router's
defaults) fixes at definition time.

* ``standard`` (the default): **one** passing ``verdict(ok=True)`` from a
  reviewer who is neither the claimant nor the delegate and whose normalised
  non-blank family differs from the writer's (``_reviewer_family_ok`` fails
  closed on a blank family, for either side) records ``review_verdict`` and
  writes ``review_passed`` (``done``, locked) immediately.
* ``high`` — D-219 requires two independent passing verdicts by default.
  Rule 3.66(f10) allows one witnessed smart verdict on a bound head.
  Auth and secrets cards retain their two distinct non-Anthropic seats.

A ``verdict(ok=False)`` from either seat returns the item to ``claimed`` exactly
as before and, because the next ``submit`` advances the submission ``round``,
discards the round's earlier verdicts.  A second change request only reopens
when it is consecutive *within the current epoch*: change requests from earlier
claims are ignored and a passing verdict resets the count.

The writer-family gate (``_reviewer_family_ok``) covers BOTH seats of BOTH
tiers: a reviewer whose family is among the item's authoritative writers may
file a change request (``ok=False``) but may never record an ACCEPT seat
(D-2458), so no ``verdict(ok=True)`` can be recorded by a writer's own family.

The waiver path (D-217, D-5658) lives in ``store_waiver``: an active D-id waiver
lets one passing verdict close a ``high`` item, with single-seat coverage and
all writer-family gates intact, except auth/secrets cards still need two
distinct non-Anthropic seat families. Waivers on ``standard`` or ``none`` items
remain refused (``bad_state``).
"""
from __future__ import annotations

import json
import re

from . import auth, context_sources, timing
from .errors import Refused
from .evidence_pr import landing_record
from .evidence_types import as_epoch, live_evidence_status, no_deploy_declaration, valid_commit_ref
from .store_outbox import _StoredReceipt
from .store_waiver import _known_family


def _read_landing(ci, git, project, sha, now):
    if valid_commit_ref(sha) and callable(getattr(ci, "merged_pr_for", None)) and git is not None:
        try:
            return landing_record(ci, project, sha, git.repo_ref(project)), now
        except Exception:  # An unreadable forge proves nothing and leaves the landing cache alone.
            pass
    return None


def _read_landings(ci, git, project, shas, now):
    return {sha: _read_landing(ci, git, project, sha, now) for sha in shas}


class ReviewMixin:
    """The ``verdict`` verb and the two-reviewer bookkeeping."""

    # ----------------------------------------------------------- verdict
    def verdict(self, principal, key, ok, reason="", *, binding=None):
        try:
            if binding is not None:
                self._seat_delivery(principal, key, ok, reason, binding)
            result = self._run(principal, "verdict", key,
                               lambda now: self._verdict(principal, key, ok, reason, now, binding))
        except _StoredReceipt as settled:
            return settled.result
        # RT-P1-JEV-SHADOW: post-commit, outside ``_write`` - see the helper.
        self._shadow_qc_accept(principal, key, ok, reason)
        return result

    def _shadow_qc_accept(self, principal, key, ok, reason):
        """Record ONE observe-only ``qc_accept`` row for the verdict just landed.

        The keeper's own accept/reject decision, shadowed exactly like
        ``review.actions.plan_actions`` shadows the planner's: through its
        injected observation hook, so the same switch
        (``PLANGRAPH_JEV``, off is a cheap no-op with no ask and no network),
        the same redaction, the same single guarded ask
        (``jev_client.MAX_TIMEOUT_S``) and the same ``[]``-on-failure rules
        apply.  ``ok`` is the rule's answer - ``accept`` for a pass, ``reject``
        for a change request - and only the verdict's evidence (reason) is
        handed to the state builder, never the word itself.

        It dispatches AFTER the verdict commits, without waiting for the ask.
        Its observer owns a separate connection and fills only its own row's
        accepted verdict outcome. The rules result is returned unchanged.

        The row is filed by :func:`plangraph.keeper.store_jev._jev_writer`, the
        shared writer mapping the worker verbs' outcome fill also uses: a
        verdict can only come from a ``reviewer``, who may not write
        ``jev_shadow``, so the keeper's own observation of the verdict rides on
        a principal that may.
        """
        try:
            # Local imports: the planner is only loaded when a hook can run, and
            # ``store_jev`` (which owns the writer mapping) is loaded with it.
            from .store_jev import _jev_writer
            from plangraph.planner import jev_shadow, jev_client
            cfg = jev_client.config_from_env()
            if not jev_client.enabled(cfg):
                return
            verdict = {"verdict": "pass" if ok else "fix", "reason": reason}
            writer = _jev_writer(principal)
            connect = jev_shadow.observer_connection(self)

            def sink(row):
                from .store import Store
                conn = connect()
                try:
                    observer = Store(conn, clock=self.clock)
                    result = observer.jev_record(writer, row)
                    # Fill exactly this decision, not another reviewer's rows.
                    with observer._write():
                        conn.execute(
                            "UPDATE jev_shadow SET outcome=?, outcome_at=? WHERE id=? AND outcome IS NULL",
                            ("accept" if ok else "reject", self._iso(self.clock()), result["id"]))
                finally:
                    conn.close()
                return True

            from plangraph.review.actions import plan_actions
            plan_actions(verdict, "review", key, store=self, principal=writer,
                         shadow=lambda observed, phase, card: jev_shadow.background(
                             lambda: jev_shadow.shadow_qc_accept(
                                 observed, phase, card, sink=sink, cfg=cfg)))
        except Exception:  # noqa: BLE001 - a shadow failure never breaks a verdict
            pass

    def _waiver_active(self, item):
        """D-217 hook: only a canonical D-id may loosen either review gate."""
        waiver = item.get("review_waiver")
        return isinstance(waiver, str) and re.fullmatch(r"D-[0-9]+", waiver) is not None

    def _epoch_change_streak(self, item):
        """Trailing ``changes_requested`` events with no pass since, this epoch.

        The lifetime count this replaces was a liveness bug: one change request
        in an earlier claim made the first change request of every later claim
        reopen the item and file a false ``changes_requested_twice`` finding.
        'Twice in a row' is consecutive *within the current epoch*, and a
        passing verdict resets the streak.
        """
        epoch = int(item["epoch"])
        streak = 0
        for row in self.conn.execute(
                "SELECT type, payload FROM events WHERE key=?"
                " AND type IN ('changes_requested', 'review_verdict')"
                " ORDER BY seq", (item["key"],)):
            payload = json.loads(row["payload"] or "{}")
            # An event without an epoch predates epoch tracking (or was
            # hand-written): it can never be "consecutive within this epoch",
            # so it is ignored rather than counted.
            if int(payload.get("epoch", -1)) != epoch:
                continue
            if row["type"] == "review_verdict":
                if payload.get("ok", True):
                    streak = 0
            else:
                streak += 1
        return streak

    def _round_verdicts(self, item):
        """Passing ``review_verdict`` payloads for this item's current round.

        Verdicts are tied to the submission round they judged: a changed verdict
        returns the item to ``claimed`` and the next ``submit`` bumps ``round``,
        so the earlier round's verdicts no longer match.
        """
        return self._current_round(item, [
            json.loads(row["payload"] or "{}") for row in self.conn.execute(
                "SELECT payload FROM events WHERE key=? AND type='review_verdict'"
                " ORDER BY seq", (item["key"],))])

    def _verdicts_by_key(self):
        """``key -> [payload]`` of every ``review_verdict`` in one query (seq order)."""
        out = {}
        for row in self.conn.execute(
                "SELECT key,payload FROM events WHERE type='review_verdict' ORDER BY seq"):
            out.setdefault(row["key"], []).append(json.loads(row["payload"] or "{}"))
        return out

    @staticmethod
    def _current_round(item, payloads):
        epoch, round_no = int(item["epoch"]), int(item.get("round") or 0)
        return [p for p in payloads
                if int(p.get("epoch", -1)) == epoch and int(p.get("round", -1)) == round_no]

    def _verdict(self, principal, key, ok, reason, now, binding):
        self._require_role(principal, "reviewer")
        item = self._get_or_refuse(key)
        self._seat_delivery(principal, key, ok, reason, binding, item)
        self._assert_unlocked(item)
        if item["state"] != "in_review":
            raise Refused("bad_state", f"{key} is {item['state']}, not in review")
        if (item.get("review_tier") or "standard") == "none":
            raise Refused("bad_state",
                          f"{key} is review_tier=none:"
                          " closes only via close_on_decision")
        if principal.name in (item["claimed_by"], item["delegate"]):
            raise Refused("same_principal", "reviewer is the claimant")
        self._require_project(principal, item["project"])
        # ``change_request=not ok``: the family gate is strict for every ACCEPT
        # seat and only lets a change request (ok=False) through.
        self._reviewer_family_ok(principal, item, self._ctx(item, now),
                                 change_request=not ok)
        if not ok:
            return self._verdict_changes(principal, key, reason, item, now, binding)
        self._require_evidence(item)
        # The slow re-verification runs before the write lock; it records exactly
        # which evidence rows it considered so the transaction can prove that set
        # is unchanged.  It runs for the first verdict too, so a stale-evidence
        # refusal never depends on a peer showing up first.
        floor = self._landing_floor(item)   # git and forge reads stay outside the write lock
        considered = self._reverify_all(item, now, floor)
        records = self._adapter("spawner_records")
        smart_leg = records.smart_verdict_leg(item, binding, _known_family(principal.family)) \
            if binding and item.get("review_tier") == "high" and records is not None else None
        with self._write():
            fresh = self._get_or_refuse(key)
            self._seat_delivery(principal, key, ok, reason, binding, fresh)
            self._assert_unlocked(fresh)
            if fresh["state"] != "in_review":
                raise Refused("conflict",
                              f"{key} is {fresh['state']}, not in review")
            if int(fresh["epoch"]) != int(item["epoch"]):
                raise Refused("conflict", f"{key} changed under the transaction")
            if (fresh.get("review_tier") or "standard") == "none":
                raise Refused("conflict",
                              f"{key} is now review_tier=none")
            if int(fresh.get("round") or 0) != int(item.get("round") or 0):
                raise Refused("conflict",
                              f"{key} changed round under the transaction")
            if (fresh["claimed_by"] != item["claimed_by"]
                    or fresh["delegate"] != item["delegate"]):
                raise Refused("conflict",
                              f"{key} changed holder under the transaction")
            if self._verified_evidence_ids(fresh) != considered:
                raise Refused("conflict",
                              f"{key} evidence changed under the transaction")
            fresh["_live_floor"] = floor
            self._require_project(principal, fresh["project"])
            self._reviewer_family_ok(principal, fresh, self._ctx(fresh, now),
                                     change_request=not ok)
            prior = self._round_verdicts(fresh)
            if any(v.get("reviewer") == principal.name for v in prior):
                raise Refused("same_principal",
                              "reviewer already passed this round")
            tier = fresh.get("review_tier") or "standard"
            if tier == "standard":
                self._check_coverage(principal, fresh, prior, need=1,
                                     sensitive=False, now=now)
                self._append(principal, key, "review_verdict",
                             self._verdict_payload(principal, fresh, binding), now)
                reply = self._pass(principal, key, reason, fresh, now, reviews_passed=1)
                return self._seat_result(binding, reply, now, prior)
            if len(prior) >= 2:
                raise Refused("conflict",
                              f"{key} already has two verdicts this round")
            if prior and not self._waiver_active(fresh):
                first_family = auth.norm_family(prior[0].get("family"))
                if first_family is None:
                    raise Refused("family_unknown",
                                  "first reviewer family unknown")
                if auth.norm_family(principal.family) == first_family:
                    raise Refused("same_family",
                                  "second reviewer shares a family")
            waived = tier == "high" and self._waiver_active(fresh)
            non_anthropic = self._card_requires_non_anthropic_seats(fresh)
            smart = bool(smart_leg) and not non_anthropic
            need = 1 if (waived or smart) and not non_anthropic else 2
            passed = len(prior) + 1
            if passed >= need:
                # Only the verdict that would close a high item is checked;
                # a refusal appends nothing and leaves the round intact.
                if non_anthropic:
                    seats = {_known_family(v.get("family")) for v in prior}
                    seats.add(_known_family(principal.family))
                    if len(seats - {None, "anthropic"}) < 2:
                        raise Refused("coverage",
                                      "insufficient_non_anthropic_seat_families: need 2")
                self._check_coverage(principal, fresh, prior, need=need,
                                     sensitive=not smart, now=now)
            payload = self._verdict_payload(principal, fresh, binding)
            if smart_leg:
                payload["leg"] = smart_leg
            self._append(principal, key, "review_verdict", payload, now)
            if passed >= need:
                reply = self._pass(principal, key, reason, fresh, now, reviews_passed=passed)
            else:
                reply = {"key": key, "state": "in_review", "reviews_passed": passed}
            return self._seat_result(binding, reply, now, prior)

    def _check_coverage(self, principal, item, prior, *, need, sensitive, now):
        """Refuse a closing verdict whose writer families are not covered.

        Runs inside the verdict write lock, after every existing gate, on the
        verdict that would close the item only.  ``writer_families`` may raise
        ``writer_unknown`` (fail closed); ``Refused('coverage', ...)`` names
        the uncovered families and, because nothing has been appended yet,
        leaves the item's state, round and verdict history untouched.
        """
        from .coverage import uncovered, writer_families

        writers = writer_families(self, item, self._ctx(item, now))
        seats = [v.get("family") for v in prior]
        seats.append(auth.norm_family(principal.family))
        missing = uncovered(writers, seats, need=need, sensitive=sensitive)
        if missing:
            raise Refused("coverage",
                          f"writer families not covered: {missing}")

    @staticmethod
    def _verdict_payload(principal, item, binding=None):
        """The ``review_verdict`` event body for *principal* on *item*."""
        return {"reviewer": principal.name,
                "family": auth.norm_family(principal.family),
                "ok": True, "epoch": item["epoch"], "round": item["round"],
                **({field: binding[field] for field in ("head", "seat_run")} if binding else {})}

    @staticmethod
    def _only_no_deploy_line_added(old, new):
        """True when ``new`` is ``old`` (an empty ``no deploy needed:`` line dropped) plus one such line with a reason."""
        if not isinstance(new, str):
            return False
        before = [line for line in (old or "").splitlines() if no_deploy_declaration({"note": line}) != ""]
        after = new.splitlines()
        return len(after) == len(before) + 1 and any(
            after[:i] + after[i + 1:] == before and no_deploy_declaration({"note": after[i]})
            for i in range(len(after)))

    def _live_status(self, item, since):
        """The code that holds ``item`` from closing (``live_evidence_status``), or ``None``."""
        return live_evidence_status(item, self._evidence(item["key"]), since)

    _SHA_TOKEN = re.compile(r"(?<![0-9A-Za-z])[0-9a-f]{7,40}(?![0-9A-Za-z])")

    def _lane_merge_decision(self, item, subject, merge_sha):
        """The first D-id the PR-less merge ``subject`` cites whose decision row names ``merge_sha`` (7 to 40
        hex digits), else ``None``. A frozen close reads the scan's decision snapshot, never the document."""
        snapshot = (self.__dict__.get("_landing_decisions") if self.__dict__.get("_frozen_lanes")
                    else self._decision_snapshot([item["key"]]))
        rows = snapshot["book"]["rows"] if snapshot else {}
        for did in context_sources.decision_ids(subject or ""):
            if any(merge_sha.startswith(token) for line in rows.get(did, ()) for token in self._SHA_TOKEN.findall(line)):
                return did
        return None

    def _require_live_evidence(self, item):
        """The one close gate; every path ends here under the write lock with the floor it pinned.

        The floor rides in ``item["_live_floor"]`` (``_landing_floor``); an item without one counts
        no deploy row at all."""
        if code := self._live_status(item, item.get("_live_floor", float("inf"))):
            raise Refused("evidence_unverified",
                          f"{code}: {item['key']} needs a verified deploy evidence row recorded at or after its "
                          "latest merge, or a 'no deploy needed: <reason>' line (D-6790)")

    _LANDING_MISS_S = 600

    def _landing_cached(self, found, now):
        if not found:
            return False
        record, at = found
        checks = record["checks"] if record else None
        unreadable = bool(checks) and checks["detail"] == "check_runs_unavailable"
        return (self.__dict__.get("_frozen_lanes") or (checks and checks["verified"])
                or (now - at < self._LANDING_MISS_S and not unreadable))

    def _landing_for(self, project, sha, *, warmed=None, now=None):
        """Read a forge landing or apply its warmed observation on the owner thread.

        Verified checks persist. Missing and non-green results expire, and
        unreadable checks are looked up again in the next refresh.
        """
        cache = self.__dict__.setdefault("_landings", {})
        now = self.now() if now is None else now
        key = project, sha
        found = cache.get(key)
        if self._landing_cached(found, now):
            timing.merge_landing_cache_hit()
            return found[0]
        if self.__dict__.get("_frozen_lanes"):
            return None
        fetched = (_read_landing(self._adapter("ci"), self._adapter("git"), project, sha, now)
                   if warmed is None else warmed.get(sha))
        if fetched is not None:
            cache[key] = fetched
            return fetched[0]
        return None

    def _warm_landings(self, project, commits, *, submit=None):
        shas = [(commit.get("merge") or {}).get("sha") or commit.get("sha") for commit in commits]
        if submit is None:
            for sha in shas:
                self._landing_for(project, sha)
            return None
        now, cache = self.now(), self.__dict__.get("_landings", {})
        misses = [sha for sha in dict.fromkeys(shas) if not self._landing_cached(cache.get((project, sha)), now)]
        pending = submit("landing_warm", _read_landings, self._adapter("ci"), self._adapter("git"),
                         project, misses, now, attempt=False)

        def finish():
            records = pending.result()
            for sha in shas:
                self._landing_for(project, sha, warmed=records, now=now)

        return finish

    def _sha_landed_at(self, project, sha, ref):
        """When *sha* landed on *ref* (epoch): the forge record, the merge that brought it in, else its own date."""
        git = self._adapter("git")
        repo = git.repo_path(project)
        if record := self._landing_for(project, sha):
            return as_epoch(record["merged_at"])
        merged = git.merge_commit_of(repo, sha, ref)
        return as_epoch(git.merge_proof_fields(repo, merged[0])[-1]) if merged else git.commit_time(repo, sha)

    def _landing_floor(self, item, shas=(), proofs=None):
        """When the item's work last landed on its pinned default ref (epoch seconds).

        ``None``: confirmed no landed work (no repository to ask, no tagged commit, named merge or verified
        sha). Infinity: work is there but a landing date cannot be read, so no deploy row counts. The latest of
        the tagged commits (``proofs`` of the automatic close when given), the named merge, the partial
        deliveries of the warm index, the commit evidence of the epoch and ``shas`` (a GO-bound head) decides.
        Reads git and the forge: call it outside the write lock. An ``apply_ops`` batch reads the
        tagged, named and partial landings before its lock (``OpBatch.floors``); inside it only the
        evidence rows are added to that pinned floor."""
        if self._adapter("git") is None:
            return None
        pinned = getattr(getattr(self, "_batch", None), "floors", {})
        try:
            item = self._with_merge_repo(item) if item["key"] not in pinned else item
            git, project, key = self._adapter("git"), self._merge_project(item), item["key"]
            if not git.repo_path(project):
                return None
            ref = item.get("_close_head") or git.repo_ref(project)
            stamps, landed = ([pinned[key]] if pinned.get(key) is not None else []), list(shas)
            if key not in pinned:
                commits = (context_sources.plan_item_commits(git, project, key, fetch=False, limit=None,
                                                             head=item.get("_close_head"))
                           if proofs is None else [])
                if commits is None:
                    return float("inf")
                stamps += [as_epoch(self._commit_landing(project, c)[2]) for c in commits]
                stamps += [as_epoch(p["merged_at"]) for p in proofs or ()]
                seen = self._named_landings
                if (key, item.get("_close_head")) in seen:
                    named_sha = seen[(key, item.get("_close_head"))]
                else:
                    named_sha = (self._named_merge_proof(item) or {}).get("landed")
                if named_sha:
                    landed.append(named_sha)
                index = self.__dict__.get("_warmed", {}).get(project)
                landed += [part["sha"] for part in context_sources.indexed_parts(index, key)]
            for row in self._evidence(key):
                if (row["kind"] in ("commit", "commit+ci") and row["verified"] and row["epoch"] == item["epoch"]
                        and row["ref"].get("sha")):
                    where = row["ref"].get("repo")
                    if not where or not git.repo_path(where):
                        where = project
                    stamps.append(self._sha_landed_at(where, row["ref"]["sha"],
                                                      ref if where == project else git.repo_ref(where)))
            stamps += [self._sha_landed_at(project, sha, ref) for sha in landed]
        except Exception:  # noqa: BLE001 - an unreadable landing never lets a stale row through
            return float("inf")
        return None if not stamps else float("inf") if None in stamps else max(stamps)

    def _pass(self, principal, key, reason, item, now, reviews_passed, release=False, flags=None):
        """Write ``done`` (and lock it) plus ``review_passed``, under the lock.

        Reached from either tier: one standard verdict, or one waived/two high
        verdicts.  The UPDATE is guarded on ``in_review`` and the epoch, so a
        peer verdict that slipped in between the pre-read and here loses.
        ``release`` ends the claim with the item (the automatic merge close).
        """
        self._require_live_evidence(item)
        cursor = self.conn.execute(
            "UPDATE items SET state='done', reviewer=?, updated_at=?"
            + (", claimed_by=NULL, delegate=NULL, lease_until=NULL" if release else "")
            + " WHERE key=? AND state='in_review' AND epoch=?",
            (principal.name, self._iso(now), key, item["epoch"]))
        self._race_guard(cursor, key, "in_review", item["epoch"])
        # The verdict event locks the item. Carry holders cleared by the guarded update.
        prior_holders = (item["claimed_by"], item["delegate"]) if release else ()
        self._append(principal, key, "review_passed",
                     {"reason": reason, **({"released": True} if release else {}),
                      **({"flags": flags} if flags else {})}, now,
                     prior_holders=prior_holders)
        return {"key": key, "state": "done", "reviews_passed": reviews_passed,
                **({"flags": flags} if flags else {})}

    def _verdict_changes(self, principal, key, reason, item, now, binding):
        """``ok=False``: return to claimed (or open on a second change)."""
        with self._write():
            fresh = self._get_or_refuse(key)
            self._seat_delivery(principal, key, False, reason, binding, fresh)
            self._assert_unlocked(fresh)
            if fresh["state"] != "in_review":
                raise Refused("conflict",
                              f"{key} is {fresh['state']}, not in review")
            if int(fresh["epoch"]) != int(item["epoch"]):
                raise Refused("conflict", f"{key} changed under the transaction")
            if (fresh.get("review_tier") or "standard") == "none":
                raise Refused("conflict",
                              f"{key} is now review_tier=none")
            if int(fresh.get("round") or 0) != int(item.get("round") or 0):
                raise Refused("conflict",
                              f"{key} changed round under the transaction")
            if (fresh["claimed_by"] != item["claimed_by"]
                    or fresh["delegate"] != item["delegate"]):
                raise Refused("conflict",
                              f"{key} changed holder under the transaction")
            # Mirror the ok=True path on the fresh row: a reviewer who was
            # re-scoped, delegated-over or made the claimant between the
            # pre-read and here must not be able to request changes either.
            if principal.name in (fresh["claimed_by"], fresh["delegate"]):
                raise Refused("same_principal", "reviewer is the claimant")
            self._require_project(principal, fresh["project"])
            # This branch is only ever reached with ``ok=False``.
            self._reviewer_family_ok(principal, fresh, self._ctx(fresh, now),
                                     change_request=True)
            prior = self._epoch_change_streak(fresh)
            second = prior >= 1
            state = "open" if second else "claimed"
            # A return to ``claimed`` is a fresh work window held by the same
            # claimant: give it a new default lease, recorded in the event so
            # ``events.fold`` and the cache agree, or the reaper (which skips
            # items with no lease) can never reclaim a dead claimant.
            lease = None if second else self._iso(now + self.default_lease)
            self._append(principal, key, "changes_requested",
                         {"state": state, "reason": reason,
                          "lease_until": lease, "epoch": fresh["epoch"],
                          "round": fresh["round"]}, now)
            if second:
                cursor = self.conn.execute(
                    "UPDATE items SET state='open', claimed_by=NULL, delegate=NULL,"
                    " reviewer=?, lease_until=NULL, updated_at=?"
                    " WHERE key=? AND state='in_review' AND epoch=?",
                    (principal.name, self._iso(now), key, item["epoch"]))
                self._finding(key, "changes_requested_twice",
                              "two reviews requested changes in a row", now)
            else:
                cursor = self.conn.execute(
                    "UPDATE items SET state='claimed', reviewer=?, lease_until=?,"
                    " updated_at=?"
                    " WHERE key=? AND state='in_review' AND epoch=?",
                    (principal.name, lease, self._iso(now), key, item["epoch"]))
            self._race_guard(cursor, key, "in_review", item["epoch"])
            # Both outcomes hand back new work, even when the claimant stays.
            self._exec_clear(self.conn, key, principal, now)
            return self._seat_result(binding, {"key": key, "state": state, "reviews_passed": 0}, now)
