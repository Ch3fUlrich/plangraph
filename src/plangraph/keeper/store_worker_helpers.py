"""Worker ownership and state guards."""
import json
import shutil
import subprocess
from copy import copy
from pathlib import Path

from . import timing
from .errors import Refused
from .evidence_types import as_epoch, valid_commit_ref
from .evidence_floor import record_bases
from .store_merge_locks import _landing_data
from .store_cards import _exec_parts, SETTABLE_STATES

_LIVE_SET = frozenset(("open", "ready", "running", "waiting", "needs_input"))
_AWAY_STATES = frozenset(("waiting", "needs_input"))
_EXEC_IDS = ("workflow_id", "run_id", "attempt")



def project_review_missing(facts):
    binary = shutil.which("plangraph") or str(Path.home() / ".local/bin/plangraph")
    try:
        proc = subprocess.run([binary, "review", "missing", "--input"],
                              input=json.dumps(facts), text=True, capture_output=True,
                              timeout=timing.io_timeout(5), check=True)
        return json.loads(proc.stdout)
    except (OSError, ValueError, subprocess.SubprocessError):
        raise Refused("evidence_unverified", "review_missing_projector_unavailable") from None


class WorkerGuardsMixin:
    def review_missing(self, principal, project, since=None):
        if not isinstance(project, str) or not project:
            raise Refused("validation", "project required for review-missing")
        self._may_manage(principal, project)
        now = self.now()
        cutoff = now - self.alert_window_s if since is None else as_epoch(since)
        if cutoff is None:
            raise Refused("validation", "invalid review-missing since")
        with timing.io_budget(45):
            facts = self._review_missing_facts(project, cutoff, now)
            result = project_review_missing(facts)
        self._review_missing_counts[project] = {"count": result["count"], "since": result["since"],
                                               "observed_at": self._iso(now),
                                               "complete": not result["unavailable"]}
        return result

    def _review_missing_facts(self, project, cutoff, now):
        # Read only the published merge scan. In particular, a squash landing may not fetch forge
        # evidence from this view, and a moved default ref must wait for the next update.
        frozen = copy(self)
        frozen.__dict__["_frozen_lanes"] = True
        git = self._adapter("git")
        scan = getattr(git, "scan_projects", None)
        repos = list(scan()) if callable(scan) else []
        unavailable, rows, counted = {}, [], []
        receipts = self._counted_seat_heads(project)
        items = {i["key"]: i for i in self._all_items() if i["project"] == project
                 and i["kind"] == "lane" and i["state"] != "cancelled" and i["review_tier"] != "none"}
        for repo in repos or [project]:
            if not frozen._warm(repo):
                unavailable[repo] = "landing_index_unavailable"
                continue
            index = frozen._warmed[repo]
            landings, paths, seen = {}, {}, set()
            for key, item in items.items():
                names = {key, item["id"]} if repo == project else {key}
                for name in sorted(names):
                    for commit in index["commits"].get(name, ()):
                        sha = commit["sha"]
                        if name not in index.get("trailed", {}).get(sha, ()):
                            continue
                        timing.check_io_deadline("review missing landing")
                        intro = (commit.get("merge") or {}).get("sha", sha)
                        landed = index.get("merged_history", {}).get(intro, (None, None))[1]
                        if (hinted := as_epoch((landed or {}).get("date"))) is not None and hinted < cutoff:
                            continue
                        if sha not in landings:
                            try:
                                landings[sha] = frozen._commit_landing(repo, commit)
                            except Refused as exc:
                                if exc.code != "evidence_unverified":
                                    raise
                                unavailable[repo] = "landing_proof_unavailable"
                                landings[sha] = None
                        if landings[sha] is None:
                            continue
                        pr, head, date, merge = landings[sha]
                        when = as_epoch(date)
                        if not pr or not valid_commit_ref(head) or not valid_commit_ref(merge) \
                                or when is None or when < cutoff or (pr, head, merge, key) in seen:
                            continue
                        if merge not in paths:
                            proc = git._run(git.repo_path(repo), ["diff", "--name-only", "--no-renames",
                                                                  "-z", f"{merge}^1", merge, "--"])
                            paths[merge] = [p for p in proc.stdout.split("\0") if p] if proc.returncode == 0 else []
                            if proc.returncode != 0:
                                unavailable[repo] = "landing_diff_unavailable"
                        seen.add((pr, head, merge, key))
                        rows.append(dict(repo=repo, pr=pr, head=head, merge_sha=merge, merged_at=self._iso(when),
                                         key=key, paths=paths[merge]))
                        if (repo == project and (key, head) in receipts) or self._review_missing_counted(
                                dict(item, _merge_project=repo), head, now):
                            counted.append(dict(repo=repo, head=head, key=key))
        return dict(since=self._iso(cutoff), landings=rows, counted=counted, unavailable=unavailable)

    def _review_missing_counted(self, item, head, now):
        adapter = self._adapter("spawner_records")
        return adapter is not None and adapter.counted_at_head(
            item, head, lambda: self._merged_writer_families(item, now),
            allow_cli_reported=not self._card_requires_non_anthropic_seats(item))

    def _open_claim_trains(self):
        return [_landing_data(row) for row in self.conn.execute(
            "SELECT * FROM landing_trains WHERE merged IS NULL AND abandoned=0"
            " ORDER BY repo, pr DESC")]

    @staticmethod
    def _claim_train(item, states, trains):
        """Find one open train head whose stack covers every unfinished dependency."""
        missing = {dep for dep in item["depends_on"] if states.get(dep) != "done"}
        if not missing:
            return None
        if (item["kind"] != "lane" or any(states.get(dep) in (None, "cancelled") for dep in missing)):
            return False
        by_head = {(train["repo"], train["head"]): train for train in trains}
        for train in trains:
            witnesses = {}
            parent = train
            visited = set()
            while parent is not None and parent["pr"] not in visited:
                visited.add(parent["pr"])
                for part in parent["parts"]:
                    for key in part.get("review_runs", {}):
                        witnesses.setdefault(key, [parent["pr"], parent["head"], part["pr"], part["head"]])
                if missing.issubset(witnesses):
                    return {"repo": train["repo"], "pr": train["pr"], "base_sha": train["head"],
                            "witnesses": {key: witnesses[key] for key in sorted(missing)}}
                parent = by_head.get((train["repo"], parent["base"]))
        return False

    def _claim_train_for(self, item):
        states = {row["dst"]: row["state"] for row in self.conn.execute(
            "SELECT e.dst, i.state FROM edges e LEFT JOIN items i ON i.key=e.dst WHERE e.src=?",
            (item["key"],))}
        trains = self._open_claim_trains() if any(state != "done" for state in states.values()) else ()
        return self._claim_train(item, states, trains)

    def _record_claim_train(self, key, epoch, train):
        self.conn.execute("DELETE FROM landing_claim_bases WHERE key=?", (key,))
        if train is not None:
            self.conn.execute(
                "INSERT INTO landing_claim_bases(key,epoch,repo,pr,head,witnesses) VALUES(?,?,?,?,?,?)",
                (key, epoch, train["repo"], train["pr"], train["base_sha"],
                 json.dumps(train["witnesses"])))

    def claim_train_base(self, key):
        """Resolve the pinned base of the current lease, including retried worker claims."""
        row = self.conn.execute(
            "SELECT b.head FROM landing_claim_bases b JOIN items i ON i.key=b.key AND i.epoch=b.epoch"
            " WHERE i.key=? AND i.state='claimed'", (key,)).fetchone()
        return row["head"] if row else None

    def _reconcile_train_claims(self, principal, repo, reason, now):
        active = self.conn.execute(
            "SELECT b.* FROM landing_claim_bases b JOIN items i ON i.key=b.key AND i.epoch=b.epoch"
            " WHERE b.repo=? AND i.state IN ('claimed','in_review')", (repo,)).fetchall()
        if not active:
            return
        trains = {row["pr"]: _landing_data(row) for row in self.conn.execute(
            "SELECT * FROM landing_trains WHERE repo=?", (repo,))}
        for claim in active:
            train = trains.get(claim["pr"])
            valid = train and not train["abandoned"] and train["head"] == claim["head"]
            for key, (pr, head, part_pr, part_head) in json.loads(claim["witnesses"]).items():
                source = trains.get(pr)
                valid = valid and source and not source["abandoned"] and source["head"] == head and any(
                    part["pr"] == part_pr and part["head"] == part_head
                    and key in part.get("review_runs", {})
                    and ("included" not in source or part_pr in source["included"])
                    for part in source["parts"])
            if not valid:
                item = self._get_or_refuse(claim["key"])
                bases = record_bases(item, self._adapter("git"))
                payload = {"reason": reason, "train": {"repo": repo, "pr": claim["pr"], "head": claim["head"]}}
                if bases:
                    payload["bases"] = bases
                    if item["project"] in bases:
                        payload["base"] = bases[item["project"]]
                self._release_claim(principal, item, payload, now)
                self._record_claim_train(claim["key"], claim["epoch"], None)

    def _check_train_dependencies(self, repo, train, included=None):
        """Verify keeper edges before the lander calls the host merge operation."""
        if problems := self._train_dependency_problems(repo, train, included):
            raise Refused("conflict", "; ".join(message for message, _ in problems))

    def _train_dependency_problems(self, repo, train, included=None):
        """Return every unmet dependency and its key for the candidate parts."""
        parts = train["parts"]
        members = {key for part in parts if included is None or part["pr"] in included
                   for key in part["items"]}
        if not members:
            return []
        landed = set()
        for row in self.conn.execute(
                "SELECT * FROM landing_trains WHERE repo=? AND merged IS NOT NULL AND pr<>?",
                (repo, train["pr"])):
            previous = _landing_data(row)
            landed.update(key for part in previous["parts"] if part["pr"] in previous.get("included", ())
                          for key in part["items"])
        states = {row["key"]: row["state"] for row in self.conn.execute("SELECT key,state FROM items")}
        dependencies = self._dep_map()
        problems = []
        for key in sorted(members):
            if key not in states:
                continue
            for dep in dependencies.get(key, ()):
                if states.get(dep) != "done" and dep not in members and dep not in landed:
                    problems.append((f"{key} cannot land before {dep}", dep))
        return problems

    def _system_phase_holder(self, principal, item):
        """Recognize only the system phase-worker claim door, not plain claims."""
        if not (principal is not None and principal.role in ("system", "phase-worker")
                and (principal.name == "system" or getattr(principal, "worker_scope", False)) and item["kind"] == "lane"
                and item["state"] == "claimed"
                and item["claimed_by"] == principal.name):
            return False
        claim = None
        for row in self.conn.execute(
                "SELECT payload FROM events WHERE key=? AND type='claimed'"
                " ORDER BY seq DESC", (item["key"],)):
            payload = json.loads(row["payload"] or "{}")
            if payload.get("epoch") == item["epoch"]:
                claim = payload
                break
        if not claim or claim.get("via") != "worker_claim":
            return False
        return self.conn.execute(
            "SELECT 1 FROM edges e JOIN items i ON i.key=e.src"
            " WHERE e.dst=? AND i.kind='gate' AND i.state!='cancelled'"
            " LIMIT 1", (item["key"],)).fetchone() is not None

    def _exec_expect_state(self, item, expected, principal=None, *, now=None,
                           claim_checked=False, park=False) -> None:
        """Check observed state inside the write lock, before recording ownership.

        ``park=True`` adds the EXEC-OBSERVED-STATE rule: a park closes the card,
        so onto a state a projector event wrote while this run was away
        (``waiting``, ``needs_input``) the run must present that state as an
        observation -- the live set, which only says "I observed nothing", does
        not stand in for one.
        """
        if expected is None:
            return
        states = [expected] if isinstance(expected, str) else expected
        if (not isinstance(states, list) or not states
                or any(not isinstance(s, str) or s not in SETTABLE_STATES
                       for s in states)):
            raise Refused("validation",
                          f"expected_state must be a state or non-empty list from {list(SETTABLE_STATES)}")
        live_set = (isinstance(expected, list)
                    and set(states) == _LIVE_SET)
        phase_holder = (live_set
                        and item["state"] == "claimed"
                        and principal is not None
                        and (principal.role == "worker"
                             or self._system_phase_holder(principal, item))
                        and item["claimed_by"] == principal.name)
        if phase_holder and not claim_checked:
            # The live-set exception must not revive a dead claim on ask or
            # complete; park already enforces this same lease rule.
            self._park_guard(principal, item, None,
                             self.clock() if now is None else now)
        if park and live_set and item["state"] in _AWAY_STATES:
            raise Refused("exec_stale_state",
                          f"{item['key']}: the live set is not an observation,"
                          f" is {item['state']!r}")
        if item["state"] not in states and not phase_holder:
            raise Refused("exec_stale_state",
                          f"{item['key']}: expected {expected!r}, is {item['state']!r}")

    def _resolve_scoped(self, principal, card):
        """Resolve *card* to its live key, refuse if unknown, check scope."""
        key = self.resolve_key(card)
        item = self._get_or_refuse(key)
        self._may_act_in(principal, item["project"])
        return key

    def _park_guard(self, principal, item, epoch, now):
        """Bind a park to the card's current claim (same rules as heartbeat/submit).

        Checked, inside the write lock, for workers and verified system phase
        holders; other router/system calls retain their administrative bypass:
        * a card with no claim (no ``claimed_by``: ``running`` set via set_state)
          has no holder to bind: only project scope applies;
        * otherwise the principal name must be the card's ``claimed_by`` or
          ``delegate`` (``_actor_or_delegate``, 403 forbidden): a worker whose
          claim was released and re-taken by another principal is refused;
        * if the body carried ``epoch`` it must equal the card's epoch
          (``_epoch_ok``, 409 epoch_stale) -- the Rust ParkPacket has no epoch,
          so the field is optional and holder + lease are the binding it has;
        * an expired lease (``lease_until`` at or before now) is refused as
          409 epoch_stale: the claim is dead and the reaper will reopen the card.
        """
        if (principal.role in ("router", "system")
                and not self._system_phase_holder(principal, item)) or not item["claimed_by"]:
            return
        self._actor_or_delegate(principal, item)
        if epoch is not None:
            self._epoch_ok(item, epoch)
        due = self._parse_iso(item["lease_until"]) if item["lease_until"] else None
        if due is not None and due.timestamp() <= now:
            raise Refused("epoch_stale", f"{item['key']}: claim lease expired")

    def _exec_gate(self, key, body, principal=None, *, record=True):
        """Check a worker verb body against the card's recorded exec owner.

        Recording runs INSIDE the caller's write lock (park's ``guard`` hook and
        complete/alarm's write block) because it may record the owner or bump
        the attempt.  RT-P1-EXEC-OWNERSHIP: a body naming any of
        ``workflow_id``/``run_id``/``attempt`` must present all three and match
        the owner (``_exec_check``: a first call records it -- from a worker
        principal only, bound to it -- a stale run, a retired run or a lower
        attempt is refused); a body without them keeps the historical
        behaviour unless the card is already owned. ``record=False`` validates
        without acquiring ownership (audit-only or no-op) -- it still runs the
        stale and retired-run fence checks, so a late call from a retired run
        can never slip past a validate-only call, and permits a plain read for
        audit-only attempts.
        """
        row = self.conn.execute(
            "SELECT exec_run_id FROM items WHERE key=?", (key,)).fetchone()
        owned = row is not None and row["exec_run_id"] is not None
        if not any(body.get(name) is not None
                   for name in ("workflow_id", "run_id", "attempt")):
            if owned:
                raise Refused("exec_stale",
                              f"{key} has an exec owner: workflow_id, run_id"
                              " and attempt are required")
            return
        parts = _exec_parts(key, (body.get("workflow_id"), body.get("run_id"),
                                  body.get("attempt")))
        self._exec_check(self.conn, key, *parts, principal=principal, record=record)

    @staticmethod
    def _exec_duplicate(item, body, final):
        """True when *body* retries a worker call that already reached *final*.

        RT-P1-EXEC-OWNERSHIP: a park whose response was lost (card already
        ``parked``) or a complete whose response was lost (card already
        ``done``) is a SUCCESS NO-OP, decided BEFORE ``expected_state``: the
        observed state the retry carries is the state the worker saw before its
        first call succeeded, so honouring it would turn a duplicate into
        ``exec_stale_state`` on every retry.  It is a duplicate only when the
        body's ``(workflow_id, run_id, attempt)`` equals the recorded owner, or
        the card has no owner and the body carries no triple -- a different run,
        a backwards attempt and a malformed triple are refused by the caller's
        stale/lower-attempt check, which runs first.
        """
        if item["state"] != final:
            return False
        parts = tuple(body.get(name) for name in _EXEC_IDS)
        if all(part is None for part in parts):   # no triple: as the gate reads it
            return item["exec_run_id"] is None
        return parts == (item["exec_workflow_id"], item["exec_run_id"],
                         item["exec_attempt"])

    # ----------------------------------------------------------- attempts
    # -------------------------------------------------------- jev outcome
    def _fill_jev_outcome(self, principal, card, outcome, *, attempt=None):
        """Fill the outcome of this card's Jev rows; observe-only, never raises.

        RT-P1-JEV-SHADOW: ``worker_park`` and ``worker_complete`` call this AFTER
        their own write transaction has committed and outside it, because the fill
        is a separate write. Numbered attempt notifications fill only that
        attempt's routing kinds; legacy park/complete notifications without a
        number fill only NULL-attempt routing rows (never all attempts), with
        the same ``exit_class``/``outcome`` text
        :func:`plangraph.planner.shadow.record_outcome` derives for the planner.

        The row is filed by :func:`plangraph.keeper.store_jev._jev_writer`, the
        same mapping the verdict's ``qc_accept`` row uses: the caller when its
        role may write ``jev_shadow`` (router/system/l1) and the synthetic
        ``system`` identity otherwise.  That matters here because the real
        attempt-finish path is a ``worker`` (or ``spawner``) - a role
        ``store_jev._WRITE_ROLES`` refuses - so testing the role first, as this
        once did, meant the outcome was never filled on the path it exists for;
        the mapping instead lands every fill on a principal that may write, so
        it can never become a swallowed refusal, for any role.

        A card with no rows is still skipped before any transaction is opened -
        an outcome only ever fills rows that exist, so a keeper that never ran
        Jev keeps its audit log and its write lock exactly as they were.
        Everything (import, refusal, store error) is swallowed: a Jev outcome is
        best-effort and can never fail or delay a worker verb.
        """
        if not card:
            return
        try:
            # Late imports: the planner and the Jev mixin are only needed when a
            # fill can actually happen (``store_jev`` imports this module).
            from .store_jev import _jev_writer
            if self.conn.execute(
                    "SELECT 1 FROM jev_shadow WHERE key=? LIMIT 1",
                    (card,)).fetchone() is None:
                return
            from plangraph.planner import shadow as shadow_mod
            shadow_mod.record_outcome(None, outcome, store=self,
                                      principal=_jev_writer(principal),
                                      card_key=card, attempt=attempt)
        except Exception:  # noqa: BLE001 - a Jev outcome never breaks a worker verb
            pass
