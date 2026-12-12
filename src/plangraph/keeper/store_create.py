"""Definition verbs for :class:`plangraph.keeper.store.Store`.

These are the verbs that create and edit the graph itself: ``create_items``,
``import_items``, ``edit_definition`` and ``set_priority``.  They only touch the
definition columns plus the ``edges`` table; the lifecycle transitions live in
``store_verbs`` and the pure helpers on the ``Store`` base class.

One state exception (D-434, widened by F4): the router edits claimed/in-review items -- its two tier fields plus ``done_criteria`` and ``depends_on`` -- bumping ``round`` so no stale verdict counts, and the event carries who edited plus the before/after values of every changed field.
"""
from __future__ import annotations

import json
import re

from ..views import cancelled_gate_dependencies
from .auth import validate_family
from .brief import creation_error, superseded_contract
from .errors import Refused
from .context_sources import decision_ids
from .credential_guard import guard
from .item_fixes import check_fix_limit
from .item_fields import (CLOCK_PREMISE_FIELDS, MODEL_FIELDS, SMALL_FIELDS, check_choices,
                          check_definition_inputs, check_kg_refs, check_model_fields)
from .note_fold import fold_checked
from .store_input import _defined_payload
from .store_tiers import (
    REVIEW_TIERS,
    _REVIEW_KEYWORD,
    _TIER_FIELDS,
    check_named_review_model,
    check_seat_clause_tier,
    default_review_tier,
    decision_tier_conflict,
    validate_decision_edit,
    tier_needs_router,
    validated_decision_tier,
    validated_review_tier,
)

#: F4: the fields the router may edit while an item is claimed/in_review --
#: D-434's two tier fields plus these two.  Anyone else fails on authorisation.
_ACTIVE_EDITABLE = _TIER_FIELDS | frozenset(("done_criteria", "depends_on"))

_EDITABLE = ("title", "description", "host", "wait", "layer", "role", "agent_id",
             "phase_kind", "fixes", "choices", "kg_refs", "estimate_h", "estimate_src",
             "done_criteria", "design_ref", "evidence_kinds",
             "depends_on", "track", "owner", "note", "review_tier")
_MAX_BATCH = 500
#: KEEPER-PRIORITY-LEVELS-AND-AGING: a lesson that happened once starts here;
#: each repeat INCIDENT LOG line raises it one level (10 at most).
LE_DEFAULT_PRIORITY = 8
_INCIDENT_LINE = re.compile(r"(?m)^\s*INCIDENT LOG\b")


def incident_lines(*texts) -> int:
    """How many INCIDENT LOG lines the item texts carry."""
    return sum(len(_INCIDENT_LINE.findall(t)) for t in texts if isinstance(t, str))


def _blank(value):
    return not (isinstance(value, str) and value.strip())


#: B3: every field ``Store._normalise`` reads; anything else folds into ``note``.
KNOWN_ITEM_FIELDS = frozenset(
    ("project", "id", "key", "title", "description", "host", "wait", "layer", "role",
     "agent_id", "phase_kind", "fixes", "choices", "kg_refs", "kind", "track", "owner", "owner_family",
     "estimate_h", "estimate_src", "depends_on", "under", "slice_parent", "corrects", "done_criteria",
     "evidence_kinds", "operator", "priority", "review_tier", "source", "note", "design_ref",
     "state"))
_ITEM_COLUMNS = ("key", "project", "id", "title", "description", "host", "wait", "layer", "role",
                 "agent_id", "phase_kind", "fixes", "choices", "kg_refs", "kind", "track", "owner",
                 "owner_family",
                 "estimate_h", "estimate_src", "done_criteria", "evidence_kinds",
                 "operator", "priority", "review_tier", "source", "note",
                 "corrects", "state",
                 "epoch", "claimed_by", "delegate", "lease_until", "reviewer",
                 "model", "created_at", "updated_at", "design_ref")


def _active_edit_only(fields):
    """A non-empty subset of ``_ACTIVE_EDITABLE``; like ``_tier_only`` an empty
    or non-mapping input answers ``False``, so those shapes keep the ordinary
    open-only refusal."""
    return (isinstance(fields, dict) and bool(fields)
            and not set(fields) - _ACTIVE_EDITABLE)


def creation_tier(raw, definition, principal, *, stored=False):
    """The tier a create stores for *principal* (D-2458: raise-only, never a clamp).

    A tier below the project default needs the router role; an ``oversight``
    create naming one is REFUSED ``oversight:tier_below_default`` -- the
    raise-only grant is a refusal, never a silent raise to the default (that
    clamp produced a high-tier item from an allowed ``standard`` create and hid
    the refusal the item contract asks for).  The one oversight exception is the
    R1 ``none`` choice for a ``question``, which the policy grants explicitly.
    """
    explicit = raw.get("review_tier") if isinstance(raw, dict) else None
    default = default_review_tier(definition["project"], definition["id"],
                                  definition.get("title"), definition.get("track"))
    if explicit is not None:
        tier = validated_review_tier(explicit)
        # Oversight may only RAISE tiers, never lower below default
        # But oversight can set tier='none' for questions (per policy)
        allowed_lowering = principal.role == "router"
        oversight_can_set_none = (principal.role == "oversight"
                                 and tier == "none"
                                 and definition.get("kind") == "question")
        if tier_needs_router(tier) and not (allowed_lowering or oversight_can_set_none):
            raise Refused("forbidden",
                          "only the router may set review_tier='none'")
        # Check if explicit tier is lower than default
        # Order: none < standard < high (none already handled above)
        tier_order = {"standard": 1, "high": 2}
        if tier != default and tier_order.get(tier, 0) < tier_order.get(default, 0):
            if not (allowed_lowering or oversight_can_set_none):
                if principal.role == "oversight":
                    # Raise-only grant: a below-default tier is refused, never
                    # silently stored as the default.
                    raise Refused(
                        "forbidden",
                        f"oversight:tier_below_default review_tier={tier!r} is"
                        f" below the {default!r} default of"
                        f" {definition['project']!r}; oversight may only create"
                        " at or above the project default")
                raise Refused(
                    "forbidden",
                    "only the router may lower review_tier below its default")
        return validated_decision_tier(tier, definition["evidence_kinds"], principal=principal, stored=stored)
    return validated_decision_tier(default, definition["evidence_kinds"], principal=principal, stored=stored)


class CreateMixin:
    """Create, import and edit item definitions."""

    # -------------------------------------------------------- create/import
    def create_items(self, principal, items, *, check=False):
        """Router (any project) or L1 (own project): create definitions.

        An optional per-item ``under: <key>`` also writes the gate -> new edge
        (the gate ``depends_on`` the new item) in the same transaction, so the
        new item reaches the goal without a router edit afterwards.
        A check authorises and validates the batch without any writes.
        """
        return self._run(principal, "create_items", None,
                         lambda now: self._create(principal, items, now, False, check=check),
                         audit=not check)

    def import_items(self, principal, items):
        """Router only: create legacy rows whose ``state`` is honoured."""
        return self._run(principal, "import_items", None,
                         lambda now: self._create(principal, items, now, True))

    @staticmethod
    def _folded_note(raw, key):
        """B3: unknown fields fold into ``note`` exactly as the importer does."""
        unknown = {name: raw[name] for name in raw
                   if name not in KNOWN_ITEM_FIELDS}
        for name, value in unknown.items():
            guard(name, value, key)
        return fold_checked(raw.get("note"), unknown, key) if unknown \
            else raw.get("note")

    def _create(self, principal, items, now, legacy, *, check=False):
        """Validate the candidate graph before writing, or return the checked keys."""
        if len(items) > _MAX_BATCH:
            raise Refused("validation", f"batch exceeds {_MAX_BATCH} items")
        if check:
            self._check_create_rows(principal, items)
        if legacy and any(isinstance(raw, dict) and raw.get("under") is not None
                          for raw in items):
            # ``under`` is a create-only attachment; a legacy import may not
            # smuggle one in (checked before _normalise resolves it).
            raise Refused("validation", "import_items does not accept 'under'")
        defs = [self._normalise_create(raw, principal, stored=legacy) for raw in items]
        for raw in items:
            if isinstance(raw, dict):
                validate_family(raw.get("owner_family"))
        for definition in defs:
            self._may_manage(principal, definition["project"])
        if principal.role != "router":
            for definition in defs:
                for dep in definition["depends_on"]:
                    if not dep.startswith(definition["project"] + ":"):
                        raise Refused("forbidden",
                                      "cross-project dependency needs the router")
        if legacy:
            # Import/replay/copy intentionally bypass the seat-clause gate:
            # existing data must remain loadable, including standard-tier rows.
            self._require_role(principal, "router")
            for definition in defs:
                if definition["state"] not in ("open", "claimed", "in_review"):
                    raise Refused("validation",
                                  "import only honours open/claimed/in_review")
        else:
            for definition in defs:
                check_definition_inputs(definition)
                check_named_review_model(definition, definition["key"])
                check_seat_clause_tier(definition.get("done_criteria"),
                                       definition["review_tier"])
                definition["state"] = "open"
        keys = [d["key"] for d in defs]
        if len(set(keys)) != len(keys):
            raise Refused("validation", "duplicate key in batch")
        for definition in defs:
            existing = self._item(definition["key"])
            if existing is not None:
                self._assert_unlocked(existing)
                raise Refused("conflict", f"{definition['key']} already exists")
        if not legacy:
            for definition in defs:
                self._check_create_criteria(definition)
        if not legacy and (error := creation_error(
                [d for d in defs if d["kind"] == "decision"])):
            raise Refused(*error.split(": ", 1))
        # Resolve/authorise existing gates before writing; batch peers are not_found.
        attach = []
        for definition in defs:
            gate = self._under_gate(principal, definition)
            if gate is not None:
                attach.append((definition, gate))
        before = self._all_items()
        # A standing ``depends_on_cancelled`` edge on the gate is not this define's
        # doing (``_validate_change`` only refuses what a change newly introduces),
        # so the define goes through and says so; repair the edge with the
        # ``depends_on`` remove form.
        blocked = {}
        for gate_key, dep in cancelled_gate_dependencies(before):
            blocked.setdefault(gate_key, []).append(dep)
        standing = [f"{gate['key']} depends on cancelled item(s) "
                    f"{', '.join(blocked[gate['key']])}; this define did not create "
                    "that edge (drop it with depends_on {remove: [...]})"
                    for gate in {g["key"]: g for _, g in attach}.values()
                    if gate["key"] in blocked]
        keys = [d["key"] for d in defs]
        check_fix_limit(before + defs, set(keys))
        # Validate cycles/reachability with gate -> new edges before inserting.
        candidate = [dict(item) for item in before] + defs
        affected = set(keys)
        if attach:
            linked = {item["key"]: item for item in candidate}
            for definition, gate in attach:
                gate_item = linked[gate["key"]]
                gate_item["depends_on"] = sorted(
                    set(gate_item.get("depends_on") or [])
                    | {definition["key"]})
                # A gate whose standing depends_on_cancelled is not this define's
                # doing is not "touched": anything NEW on it is refused all the same.
                if gate["key"] not in blocked:
                    affected.add(gate["key"])
        self._validate_change(candidate, before, affected=affected)
        if check:
            self._check_create_limits(principal, defs, attach)
            return {"checked": keys}
        with self._write():
            self._check_create_limits(principal, defs, attach)
            for definition in defs:
                self._insert_item(principal, definition, now)
            for definition, gate in attach:
                # Re-read the gate under the lock: it may have been done or
                # cancelled between the read above and here.  The guarded
                # UPDATE both proves the row is the one we read and touches its
                # updated_at, then the gate -> new edge goes in beside it.
                cursor = self.conn.execute(
                    "UPDATE items SET updated_at=? WHERE key=? AND state=?"
                    " AND epoch=?",
                    (self._iso(now), gate["key"], gate["state"], gate["epoch"]))
                self._row_guard(cursor, gate["key"], gate["state"],
                                gate["epoch"])
                self.conn.execute(
                    "INSERT INTO edges(src,dst,rel) VALUES(?,?, 'depends_on')",
                    (gate["key"], definition["key"]))
                self._append(principal, gate["key"], "item_defined",
                             {"fields": ["depends_on"]}, now)
        result = {"created": keys}
        if attach:
            result["attached"] = [{"key": definition["key"],
                                   "under": gate["key"]}
                                  for definition, gate in attach]
        if standing and defs:
            result["warnings"] = list(standing)
        if any(not definition.get("description") for definition in defs):
            result.setdefault("warnings", []).append(
                "description missing: brief will be empty")
        conflicts = sum(decision_tier_conflict(d["review_tier"], d["evidence_kinds"]) for d in defs)
        if legacy and conflicts:
            result.setdefault("warnings", []).append(
                f"imported {conflicts} stored item(s) with decision-only evidence and review_tier != 'none'")
        return result

    @staticmethod
    def _check_create_criteria(definition):
        """Require a dedicated done criterion on a new lane."""
        if definition["kind"] == "lane" and _blank(definition.get("done_criteria")):
            raise Refused("done_criteria_missing",
                          f"{definition['key']}: a lane needs done_criteria "
                          "(a 'Done when:' sentence in the description is not enough)")

    def _check_create_limits(self, principal, definitions, attachments):
        """Validate dependency caps and slice parent eligibility."""
        self._check_definition_dependency_caps(definitions, attachments)
        for definition in definitions:
            if parent := definition["slice_parent"]:
                self._check_slice_parent(principal, parent)

    def _check_create_rows(self, principal, items):
        """Collect independent row refusals before checking the batch graph."""
        errors = []
        for index, raw in enumerate(items, 1):
            def record(error):
                errors.append(f"item {index}: {error}")

            if not isinstance(raw, dict):
                record("validation: item must be an object")
                continue
            if error := creation_error([raw]):
                record(error)
            try:
                definition = self._normalise_create(raw, principal)
                self._may_manage(principal, definition["project"])
            except Refused as exc:
                record(exc)
                continue
            for validate in (
                lambda: self._check_create_criteria(definition),
                lambda: check_definition_inputs(definition),
                lambda: check_named_review_model(definition, definition["key"]),
                lambda: check_seat_clause_tier(definition.get("done_criteria"),
                                               definition["review_tier"]),
                lambda: self._under_gate(principal, definition),
            ):
                try:
                    validate()
                except Refused as exc:
                    record(exc)
        if errors:
            raise Refused("validation", "\n".join(errors))

    def _under_gate(self, principal, definition):
        """The gate ``definition['under']`` names, or ``None`` for no attach.

        The key was qualified by ``_normalise`` (a bare id means the new item's
        project, then the alias table).  The gate must exist, the caller must
        manage its project, a non-router may only attach inside the new item's
        own project, and a DONE/cancelled gate is ``bad_state`` (locked gates
        are refused by ``_assert_unlocked``).
        """
        gate_key = definition.get("under")
        if not gate_key:
            return None
        gate = self._get_or_refuse(gate_key)
        self._may_manage(principal, gate["project"])
        if principal.role != "router" and gate["project"] != definition["project"]:
            raise Refused("forbidden",
                          "cross-project 'under' needs the router")
        if gate["state"] in ("done", "cancelled"):
            raise Refused("bad_state", f"{gate['key']} is {gate['state']}")
        self._assert_unlocked(gate)
        return gate

    def _normalise_create(self, raw, principal, *, stored=False):
        """Validate a new definition and capture its explicit note before folding metadata."""
        self._checked_priority(raw.get("priority", 0))
        definition = self._normalise(raw)
        # Only a note that cites a decision is recorded: every other creation keeps its
        # exact event payload, so existing event kinds hash as before.
        if not stored and decision_ids(raw.get("note")):
            definition["premise_note"] = raw["note"]
        if not stored and raw.get("priority") is None \
                and definition["id"].startswith("LE-"):
            definition["priority"] = LE_DEFAULT_PRIORITY
        definition["review_tier"] = (creation_tier(raw, definition, principal, stored=True)
                                     if stored else self._tier_for(raw, definition, principal))
        return definition

    def _tier_for(self, raw, definition, principal):
        """The tier to store: an explicit (validated) value, else the default.

        An explicit tier LOWER than the computed default requires the router role.
        Raising or keeping the same tier is allowed for router and L1.
        """
        return creation_tier(raw, definition, principal)

    def _insert_item(self, principal, definition, now):
        """Insert one definition and record the premise values available at creation."""
        state = definition["state"]
        epoch = 1 if state in ("claimed", "in_review") else 0
        row = {
            "key": definition["key"], "project": definition["project"],
            "id": definition["id"], "title": definition.get("title", ""),
            "description": definition.get("description"),
            "host": definition.get("host"),
            "wait": definition.get("wait"),
            **{name: definition.get(name) for name in MODEL_FIELDS},
            "fixes": definition.get("fixes"),
            "choices": definition.get("choices"),
            "kg_refs": definition.get("kg_refs"),
            "kind": definition.get("kind", "lane"), "track": definition.get("track"),
            "owner": definition.get("owner"),
            "owner_family": definition.get("owner_family"),
            "estimate_h": definition.get("estimate_h"),
            "estimate_src": definition.get("estimate_src"),
            "done_criteria": definition.get("done_criteria"), "design_ref": definition.get("design_ref"),
            "evidence_kinds": json.dumps(definition.get("evidence_kinds") or ["any"]),
            "operator": 1 if definition.get("operator") else 0,
            "priority": int(definition.get("priority") or 0),
            "review_tier": definition["review_tier"],
            "source": definition.get("source"), "note": definition.get("note"),
            "corrects": definition.get("corrects"), "state": state, "epoch": epoch,
            "claimed_by": (definition.get("owner")
                           if state in ("claimed", "in_review") else None),
            "delegate": None, "lease_until": None,
            "reviewer": None, "model": None, "created_at": self._iso(now),
            "updated_at": self._iso(now),
        }
        placeholders = ",".join("?" for _ in _ITEM_COLUMNS)
        self.conn.execute(
            f"INSERT INTO items({','.join(_ITEM_COLUMNS)}) VALUES({placeholders})",
            tuple(row[column] for column in _ITEM_COLUMNS))
        for dep in definition.get("depends_on") or []:
            self.conn.execute(
                "INSERT INTO edges(src,dst,rel) VALUES(?,?, 'depends_on')",
                (definition["key"], dep))
        created = {"state": "open", "priority": row["priority"],
                   "review_tier": row["review_tier"]}
        if "premise_note" in definition:
            created["premise_note"] = definition["premise_note"]
        for name in SMALL_FIELDS:
            if row[name] is not None:
                created[name] = row[name]
        if parent := definition.get("slice_parent"):
            created["slice_parent"] = parent
        if definition.get("rehomed_from"):
            created["rehomed_from"] = definition["rehomed_from"]
        self._append(principal, definition["key"], "item_created", created, now)
        if state in ("claimed", "in_review"):
            self._append(principal, definition["key"], "claimed",
                         {"epoch": 1, "claimed_by": definition.get("owner"),
                          "legacy": True}, now)
        if state == "in_review":
            self._append(principal, definition["key"], "submitted",
                         {"legacy": True}, now)

    # ------------------------------------------------------ edit/priority
    def edit_definition(self, principal, key, fields):
        """Edit an item's definition (router-only on a claimed/in-review item).

        A done_criteria/depends_on edit on an active item BUMPS ``epoch`` (old
        evidence and verdicts stop counting; tier-only edits just bump
        ``round``).  The result then carries the new ``epoch``: the claimant's
        old epoch token fails ``_epoch_ok``, so it must re-read the item;
        lease and claimed_by stay.
        """
        return self._run(principal, "edit_definition", key,
                         lambda now: self._edit(principal, key, fields, now))

    def _edit(self, principal, key, fields, now, *, deps_derived=False):
        has_priority = isinstance(fields, dict) and "priority" in fields
        prio = fields["priority"] if has_priority else None
        rest = ({name: value for name, value in fields.items()
                 if name != "priority"} if has_priority else fields)
        rest, amendment = self._criteria_amendment_fields(rest, key)
        if has_priority:
            # Same order as ``_priority``: role, value, then the item lookup.
            self._require_role(principal, "router", "oversight")
            self._checked_priority(prio)
            if not rest:
                with self._write():
                    self._apply_priority(principal, key, prio, now)
                return {"key": key, "priority": int(prio)}
        item = self._get_or_refuse(key)
        self._assert_unlocked(item)
        holder_edit = (principal.role != "router" and item["state"] == "claimed"
                       and item["claimed_by"] == principal.name
                       and isinstance(rest, dict) and set(rest) == {"depends_on"})
        if holder_edit:
            self._require_project(principal, item["project"])
            self._operator_dep_lease(item, now)
            self._operator_dep_addition(item, rest["depends_on"])
        else:
            self._may_manage(principal, item["project"])
        # D-434 + F4: the router's narrow exception -- the tier fields plus
        # done_criteria/depends_on alone on a claimed/in-review item; anyone
        # else fails on authorisation, not state.
        tier_edit = (item["state"] in ("claimed", "in_review")
                     and _active_edit_only(rest))
        merge_note_edit = (principal.role == "router" and item["state"] == "in_review"
                           and isinstance(rest, dict) and set(rest) == {"note"}
                           and self._only_merge_repo_note_changed(item.get("note"), rest["note"]))
        # The authenticated router alone (not a granted L1 acting as router) may add the reason a landed
        # item needs to close: in place, so its epoch, evidence and verdicts stay.
        no_deploy_edit = (principal.role == "router" and getattr(principal, "audit_role", "router") == "router"
                          and item["state"] in ("claimed", "in_review") and isinstance(rest, dict)
                          and set(rest) == {"note"} and self._only_no_deploy_line_added(item.get("note"), rest["note"]))
        if tier_edit and principal.role != "router" and not holder_edit:
            raise Refused("forbidden", "only the router may edit tier fields, "
                          "done_criteria or depends_on while an item is "
                          "claimed or in review")
        if item["state"] != "open" and not (tier_edit or merge_note_edit or no_deploy_edit):
            raise Refused("bad_state", f"{key} is {item['state']}, not open")
        if not isinstance(rest, dict):
            raise Refused("validation", "edit body must be a mapping")
        unknown = set(rest) - set(_EDITABLE)
        if unknown:
            raise Refused("validation", f"not editable: {sorted(unknown)}")
        rest = dict(rest)
        if isinstance(rest.get("depends_on"), dict):
            # ``{"add": [...], "remove": [...]}``: edges named one by one, so a gate
            # over the list cap can still drop one without passing the whole list.
            rest["depends_on"] = self._deps_from_form(item, rest["depends_on"])
            deps_derived = True
        edit_fields = dict(rest)
        self._check_text(edit_fields, key)        # caps + credential guard (incl. estimate_src)
        check_named_review_model(edit_fields, key)
        # PG-ESTIMATE-SRC-EDIT: an estimate needs a stated source, otherwise the
        # audit-meta ``default`` marker keeps flagging the item forever.  An
        # ``estimate_h`` edit that does not say where the number came from
        # attributes it to the editing principal and records the auto-fill.
        auto_src = False
        effective_h = edit_fields.get("estimate_h", item.get("estimate_h"))
        if "estimate_h" in edit_fields and effective_h is None:
            # Clearing the estimate clears its source; a source cannot outlive it.
            if edit_fields.get("estimate_src") is not None:
                raise Refused("validation", "estimate_src needs an estimate_h")
            edit_fields["estimate_src"] = None
        elif "estimate_h" in edit_fields and "estimate_src" not in edit_fields:
            edit_fields["estimate_src"] = principal.name
            auto_src = True
        if edit_fields.get("estimate_src") is not None or (
                "estimate_src" in edit_fields and effective_h is not None):
            src = edit_fields["estimate_src"]
            if not isinstance(src, str) or not src.strip():
                raise Refused("validation", "estimate_src must be a non-empty string")
            if effective_h is None:
                raise Refused("validation", "estimate_src needs an estimate_h")
        check_model_fields(edit_fields, item["kind"], key)
        if (item["kind"] == "lane" and "done_criteria" in edit_fields
                and _blank(edit_fields["done_criteria"])):
            raise Refused("done_criteria_missing",
                          f"{key}: an edit may not empty done_criteria of a lane")
        if "review_tier" in edit_fields:
            validated_review_tier(edit_fields["review_tier"])
            if (item["review_tier"] == "high"
                    and edit_fields["review_tier"] == "standard"
                    and principal.role != "router"):
                raise Refused("forbidden", "only the router may lower review_tier")
        # X7b: the *resulting* (tier, evidence_kinds) pair must hold, so an edit
        # of either field alone cannot leave a `none` item with looser evidence.
        # Legacy row shapes missing review_tier use the standard default.
        resulting_tier = edit_fields.get("review_tier", item.get("review_tier") or "standard")
        if (tier_needs_router(resulting_tier) and resulting_tier != item["review_tier"]
                and principal.role != "router"):
            raise Refused("forbidden", "only the router may set review_tier='none'")
        validate_decision_edit(item, edit_fields, principal)
        # Preserve caller declarations separately from automatic escalation.
        decision_fields = dict(edit_fields)
        before = self._all_items()
        candidate = self._all_items()
        me = next(it for it in candidate if it["key"] == key)
        by_key = {it["key"]: it for it in candidate}
        dropped = []
        for field, value in edit_fields.items():
            if field == "depends_on":
                if not isinstance(value, (list, tuple)):
                    raise Refused("validation", "depends_on must be a list")
                if any(not isinstance(d, str) for d in value):
                    raise Refused("validation",
                                  "depends_on entries must be strings")
                deps = sorted({self._qualify(item["project"], d) for d in value})
                # A dependency on an item that is cancelled is dropped from the
                # resulting list instead of refusing the edit: the rest of the
                # list stands, the caller is told what went away, and the graph
                # validates (views.validate would report depends_on_cancelled).
                # An unknown key is kept here and refused by _validate_change.
                kept = []
                for dep in deps:
                    target = by_key.get(dep)
                    if target is not None and target["state"] == "cancelled":
                        # A holder cannot use router cleanup to remove an old edge.
                        if holder_edit:
                            raise Refused("forbidden", "operator dependencies must be additions only")
                        dropped.append(f"dropped cancelled dependency {dep}")
                        continue
                    kept.append(dep)
                if any(not d.startswith(item["project"] + ":") for d in kept) \
                        and principal.role != "router":
                    raise Refused("forbidden",
                                  "cross-project dependency needs the router")
                me["depends_on"] = kept
            elif field == "kg_refs":
                value = edit_fields["kg_refs"] = me["kg_refs"] = check_kg_refs(value, key)
            elif field == "choices":
                value = edit_fields["choices"] = me["choices"] = check_choices(
                    value, item["kind"], key)
            elif field == "fixes" and value is not None:
                if not isinstance(value, str) or not value:
                    raise Refused("validation", "fixes must be a key string or null")
                value = edit_fields["fixes"] = me["fixes"] = self._qualify(
                    item["project"], value)
            else:
                me[field] = value
        if "review_tier" not in edit_fields and me.get("review_tier") == "standard":
            # A title/track rename into risky territory raises standard->high;
            # an explicit tier in the same edit (or an already-high/none
            # item) is never touched, so this never lowers.  (``id`` is not
            # editable, so there is nothing to watch there.)
            renamed = [edit_fields[field] for field in ("title", "track")
                       if field in edit_fields]
            if any(isinstance(value, str) and _REVIEW_KEYWORD.search(value)
                   for value in renamed):
                edit_fields["review_tier"] = "high"
                me["review_tier"] = "high"
        if any(field in edit_fields and edit_fields[field] != item.get(field)
               for field in ("done_criteria", "review_tier")):
            resulting_tier = edit_fields.get(
                "review_tier", item.get("review_tier") or "standard")
            check_seat_clause_tier(
                edit_fields.get("done_criteria", item.get("done_criteria")),
                resulting_tier)
        check_fix_limit(candidate, {key})
        self._validate_change(candidate, before, affected={key})
        assignments = [field for field in edit_fields if field != "depends_on"]
        # F4 audit: the claimed/in-review exception is the router editing an
        # active item's definition, so the event says what every changed field
        # was and became.  ``depends_on`` reports the final (qualified,
        # cancelled-dropped) edge list, not the caller's raw input.
        audit_after = {name: (me["depends_on"] if name == "depends_on"
                              else edit_fields[name]) for name in edit_fields}
        self._check_criteria_amendment(item, edit_fields, amendment)
        with self._write():
            # Re-read inside the transaction: a competitor may have claimed or
            # otherwise moved the item between the read above and here.
            fresh = self._get_or_refuse(key)
            audit_before = {name: fresh.get(name) for name in edit_fields}
            self._assert_unlocked(fresh)
            states = ("claimed", "in_review") if tier_edit else ("open",)
            if merge_note_edit or no_deploy_edit:
                states = ("in_review",) if merge_note_edit else ("claimed", "in_review")
                if fresh.get("note") != item.get("note"):
                    raise Refused("conflict", f"{key} note changed under the transaction")
            if fresh["state"] not in states or fresh["epoch"] != item["epoch"]:
                raise Refused("conflict",
                              f"{key} changed under the transaction")
            if holder_edit:
                self._require_project(principal, fresh["project"])
                self._operator_dep_lease(fresh, now)
                if fresh["state"] != "claimed" or fresh["claimed_by"] != principal.name:
                    raise Refused("forbidden", "only the claim holder may add operator dependencies")
                self._operator_dep_addition(fresh, rest["depends_on"])
            else:
                self._may_manage(principal, fresh["project"])
            bump_epoch = tier_edit and ("done_criteria" in edit_fields or "depends_on" in edit_fields)
            if {"description", "design_ref"} & edit_fields.keys():
                check_definition_inputs({**fresh, **edit_fields})
            # Re-check tier/evidence under the lock, including open-item edits.
            validate_decision_edit(fresh, decision_fields, principal)
            self._check_criteria_amendment(fresh, edit_fields, amendment)
            if tier_edit:
                # Bump the round like ``submit`` does: earlier verdicts stop
                # matching ``_round_verdicts`` -- no stale count under the new tier.
                round_no = int(fresh.get("round") or 0) + 1
                if bump_epoch:
                    # An epoch bump voids old evidence (evidence.epoch == items.epoch)
                    # and verdicts keyed (epoch, round); the claimant's old epoch token
                    # then fails _epoch_ok, the claimant must re-read the item;
                    # lease and claimed_by stay.
                    new_epoch = int(item["epoch"]) + 1
            if assignments:
                sets = ", ".join(f"{field}=?" for field in assignments)
                values = [self._stored(field, edit_fields[field]) for field in assignments]
                if tier_edit:
                    sets += ", round=?"
                    values.append(round_no)
                    if bump_epoch:
                        sets += ", epoch=?"
                        values.append(new_epoch)
                guard = "/".join(states)
                cursor = self.conn.execute(
                    f"UPDATE items SET {sets}, updated_at=?"
                    f" WHERE key=? AND state IN ({','.join('?' for _ in states)})"
                    " AND epoch=?",
                    (*values, self._iso(now), key, *states, item["epoch"]))
                self._race_guard(cursor, key, guard, item["epoch"])
            elif tier_edit:
                # A depends-on-only active edit: no definition column to set,
                # but the state guard still has to be proven and the round
                # bumped exactly like the assignments branch does.
                guard = "/".join(states)
                cursor = self.conn.execute(
                    "UPDATE items SET round=?, epoch=?, updated_at=?"
                    f" WHERE key=? AND state IN ({','.join('?' for _ in states)})"
                    " AND epoch=?",
                    (round_no, new_epoch, self._iso(now), key, *states, item["epoch"]))
                self._race_guard(cursor, key, guard, item["epoch"])
            else:
                self._guarded_touch(key, ("open",), item["epoch"])
            if "depends_on" in edit_fields:
                # D-2458/1: _validate_change above ran on the pre-lock graph;
                # a reverse edge committed in that window would land here
                # unchecked.  Repeat it on the graph as it is under the lock,
                # through the same call, so the refusal code is identical and
                # no cycle can be stored.
                self._recheck_change_under_lock(key, me["depends_on"], deps_derived)
                self.conn.execute("DELETE FROM edges WHERE src=?", (key,))
                for dep in me["depends_on"]:
                    self.conn.execute(
                        "INSERT INTO edges(src,dst,rel) VALUES(?,?, 'depends_on')",
                        (key, dep))
            payload = _defined_payload(edit_fields)
            if auto_src:
                # The event says the source was written by this edit, not asked
                # for by the caller (``fold`` ignores the extra key).
                payload["estimate_src_auto"] = True
            if tier_edit:
                # D-434 marker: the state the router edited through; the fold
                # reads it to replay the round bump that voids verdicts.
                payload["while"] = fresh["state"]
                if bump_epoch:
                    payload["new_epoch"] = new_epoch
                # F4 audit keys: ``fold`` ignores names it does not compare.
                payload["who"] = principal.name
                payload["before"] = audit_before
                payload["after"] = audit_after
            else:
                premise = [name for name in CLOCK_PREMISE_FIELDS if name in edit_fields]
                if premise:
                    payload["before"] = {name: audit_before[name] for name in premise}
                    payload["after"] = {name: audit_after[name] for name in premise}
            seq, _ = self._append(principal, key, "item_defined", payload, now)
            self._record_criteria_amendment(seq, principal, fresh, edit_fields, amendment, now)
            if has_priority:
                self._apply_priority(principal, key, prio, now)
            else:
                self._raise_for_incidents(principal, item, edit_fields, now)
        if "description" in edit_fields and superseded_contract(me):
            dropped.extend([
                "Superseded plan contract, update title and done_criteria together with description.",
                f"title: {me.get('title') or ''}",
                f"done_criteria: {me.get('done_criteria') or ''}",
            ])
        result = {"key": key}
        if bump_epoch:
            result["epoch"] = new_epoch
        if dropped:
            result["warnings"] = dropped
        return result

    def _operator_dep_addition(self, item, value):
        """Claim holders may only extend their wait graph with open human steps."""
        if not isinstance(value, (list, tuple)) or any(not isinstance(d, str) for d in value):
            raise Refused("forbidden", "only adding open operator dependencies is allowed")
        deps = {self._qualify(item["project"], d) for d in value}
        old = {self._qualify(item["project"], d) for d in item["depends_on"]}
        added = deps - old
        if not added or not old <= deps:
            raise Refused("forbidden", "operator dependencies must be additions only")
        for dep in added:
            # Refuse before lookup, using the same response as an unknown or
            # ineligible local target: holders must not get an existence oracle.
            if not dep.startswith(item["project"] + ":"):
                raise Refused("forbidden", "added dependencies must be open operator items")
            target = self._item(dep)
            if target is None or not target["operator"] or target["state"] != "open":
                raise Refused("forbidden", "added dependencies must be open operator items")

    def _operator_dep_lease(self, item, now):
        # Legacy imports can have a holder but no lease. They must release and
        # claim normally before using this live-claim-only editing exception.
        lease = self._parse_iso(item.get("lease_until"))
        if lease is None or lease.timestamp() <= now:
            raise Refused("forbidden", "a live claim lease is required to add operator dependencies")

    def _recheck_change_under_lock(self, key, deps, deps_derived):
        """Repeat the pre-lock ``_validate_change`` on the graph under the lock.

        D-2458/1: the holder's cycle check runs before ``BEGIN IMMEDIATE``, so
        a concurrent writer committing the reverse edge in that window would
        not be seen and the new edge would close a cycle.  ``_all_items`` reads
        inside the transaction and ``_validate_change`` is the very call the
        pre-lock check used, so a refused edit reports the same code and
        message (``cycle`` first) and nothing of it is written.
        """
        current = self._all_items()
        index = {row["key"]: row for row in current}
        previous = index[key]["depends_on"] if deps_derived else None
        self._check_dependency_cap(key, deps, index, previous)
        after = []
        for row in current:
            candidate = dict(row)
            if candidate["key"] == key:
                candidate["depends_on"] = list(deps)
            after.append(candidate)
        self._validate_change(after, current, affected={key})

    def set_priority(self, principal, key, n):
        return self._run(principal, "set_priority", key,
                         lambda now: self._priority(principal, key, n, now))

    def _priority(self, principal, key, n, now):
        self._require_role(principal, "router", "oversight")
        self._checked_priority(n)
        with self._write():
            self._apply_priority(principal, key, n, now)
            return self._finish_retryable_write(principal, {"key": key, "priority": int(n)})

    @staticmethod
    def _checked_priority(n):
        if isinstance(n, bool) or not isinstance(n, int):
            raise Refused("validation", "priority must be an integer")
        if not 0 <= n <= 10:
            raise Refused("validation", "priority must be between 0 and 10")
        return int(n)

    def _raise_for_incidents(self, principal, item, fields, now):
        """A new INCIDENT LOG line on an LE item raises it one level (max 10)."""
        if not item["id"].startswith("LE-"):
            return
        old = incident_lines(item.get("description"), item.get("note"))
        new = incident_lines(fields.get("description", item.get("description")),
                             fields.get("note", item.get("note")))
        current = int(self._item(item["key"])["priority"] or 0)
        target = min(10, current + max(0, new - old))
        if target > current:
            self._apply_priority(
                principal, item["key"], target, now,
                reason=f"incident: {new - old} new INCIDENT LOG line(s), "
                       f"{current} -> {target}")

    def _apply_priority(self, principal, key, n, now, reason=None):
        # Read and assert inside the transaction: the item may have been
        # cancelled or marked DONE before we take the write lock, and must then
        # get no priority change and no event.  The guarded UPDATE proves the
        # row we read is the one we changed.
        item = self._get_or_refuse(key)
        self._assert_unlocked(item)
        cursor = self.conn.execute(
            "UPDATE items SET priority=?, updated_at=?"
            " WHERE key=? AND state=? AND epoch=?",
            (int(n), self._iso(now), key, item["state"], item["epoch"]))
        self._row_guard(cursor, key, item["state"], item["epoch"])
        payload = {"priority": int(n)}
        if reason:
            payload.update({"was": int(item["priority"] or 0), "reason": reason})
        self._append(principal, key, "priority_set", payload, now)


def oversight_definition(raw):
    """Pure default for policy callers; store supplies its alias-aware normalizer."""
    from types import SimpleNamespace
    from .store_input import InputMixin

    class Normalizer(InputMixin, CreateMixin):
        def resolve_key(self, key):
            return key

    return Normalizer()._normalise_create(raw, SimpleNamespace(role="oversight"))
