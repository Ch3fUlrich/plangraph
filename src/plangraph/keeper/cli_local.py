"""Pure read-only fallbacks computed from a local ``plan.snapshot.json``.

Used only when the keeper is unreachable: the snapshot already carries every
field these helpers need, and :mod:`plangraph.views` supplies the graph maths,
so the CLI can still answer read verbs offline.
"""
from __future__ import annotations

from .. import views
from .item_fields import MODEL_FIELDS

__all__ = ["evidence_ref", "resolve_alias", "local_show", "local_alerts",
           "local_digest"]


def evidence_ref(args) -> dict:
    """Build the evidence ``ref`` from the CLI flags for one kind."""
    kind = args.kind
    if kind == "commit+ci":
        return {"commit": args.commit}
    if kind == "local":
        ref = {}
        if getattr(args, "commit", None) is not None:
            ref["commit"] = args.commit
        if getattr(args, "evidence_command", None) is not None:
            ref["command"] = args.evidence_command
        if getattr(args, "exit_code", None) is not None:
            ref["exit_code"] = args.exit_code
        return ref
    if kind == "run-record":
        ref = {"run_id": args.run}
        for key in ("host", "writer"):
            if getattr(args, key, None) is not None:
                ref[key] = getattr(args, key)
        return ref
    if kind == "semaphore-task":
        ref = {"task_id": args.task, "project_id": getattr(args, "project", None)}
        if getattr(args, "template", None):
            ref["template"] = args.template
        return ref
    if kind == "decision":
        return {"id": args.decision}
    if kind == "deploy" and getattr(args, "ref", None):
        # The deploy row as `land-train deploy-apply` writes it: host, unit, is_active and the oneshot fields.
        import json
        ref = json.loads(args.ref)
        if not isinstance(ref, dict):
            raise SystemExit("--ref must be a JSON object")
        return ref
    ref = {}
    for key, value in (("commit", args.commit), ("run_id", args.run),
                       ("task_id", args.task), ("id", args.decision)):
        if value:
            ref[key] = value
    return ref


def resolve_alias(aliases, key):
    """Follow ``old -> new`` aliases to the live key (``key`` if none).

    The snapshot-shaped counterpart of ``Store.resolve_key``: same 16-hop cap,
    so a cyclic alias table cannot loop forever.
    """
    for _ in range(16):
        if key not in (aliases or {}):
            break
        key = aliases[key]
    return key


def local_show(items, key, aliases=None) -> dict:
    """The same shape as ``Store.show``, from snapshot items."""
    key = resolve_alias(aliases, key)
    index = {it["key"]: it for it in items}
    item = index.get(key)
    if item is None:
        raise KeyError(key)
    deps = [{"key": dep, "state": index.get(dep, {}).get("state")}
            for dep in item.get("depends_on") or []]
    unblocks = sorted(o["key"] for o in items
                      if key in (o.get("depends_on") or [])
                      and o.get("state") not in ("done", "cancelled"))
    return {"key": key, "title": item.get("title"),
            "description": item.get("description"), "host": item.get("host"),
            "wait": item.get("wait"),
            **{name: item.get(name) for name in MODEL_FIELDS},
            "waits_on_operator": bool(item.get("operator"))
            and item.get("state") not in ("done", "cancelled"),
            "project": item.get("project"),
            "kind": item.get("kind"), "track": item.get("track"),
            "owner": item.get("owner"), "state": item.get("state"),
            "priority": item.get("priority"), "epoch": item.get("epoch"),
            "claimed_by": item.get("claimed_by"), "delegate": item.get("delegate"),
            "lease_until": item.get("lease_until"), "reviewer": item.get("reviewer"),
            "done_criteria": item.get("done_criteria"), "note": item.get("note"),
            **({"design_ref": item["design_ref"]} if item.get("design_ref") else {}),
            "review_tier": item.get("review_tier"),
            "evidence_kinds": item.get("evidence_kinds"),
            "corrects": item.get("corrects"), "fixes": item.get("fixes"),
            "fixed_by": sorted(o["key"] for o in items if o.get("fixes") == key),
            "depends_on": deps,
            "unblocks": unblocks, "evidence": item.get("evidence") or [],
            "incidents": item.get("incidents") or []}


def local_alerts(items, project) -> dict:
    """A reduced alert set: the snapshot has no audit findings or refusals."""
    scope = [it for it in items
             if project is None or it.get("project") == project]
    ready = views.ready(items, project=project)
    in_flight = any(it.get("state") in ("claimed", "in_review") for it in scope)
    goal_open = any(it.get("kind") == "goal"
                    and it.get("state") not in ("done", "cancelled")
                    for it in scope)
    return {
        "lease_expiring": sorted(
            ({"key": it["key"], "claimed_by": it.get("claimed_by"),
              "lease_until": it.get("lease_until")}
             for it in scope if it.get("state") == "claimed"
             and it.get("lease_until")), key=lambda x: x["key"]),
        "review_overdue": sorted(it["key"] for it in scope
                                 if it.get("state") == "in_review"),
        "findings": [], "refusals": [],
        "stalled": bool(scope) and not ready and not in_flight and goal_open,
        "warnings": views.warnings(scope),
    }


def local_digest(items) -> dict:
    counts = {}
    for it in items:
        bucket = counts.setdefault(it.get("project"),
                                   {"open": 0, "claimed": 0, "in_review": 0,
                                    "done": 0, "cancelled": 0, "stalled": False})
        state = it.get("state")
        if state in bucket:
            bucket[state] += 1
    for name in counts:
        counts[name]["stalled"] = local_alerts(items, name)["stalled"]
    done = [it for it in items if it.get("state") == "done"]
    levels = {str(n): 0 for n in range(10, -1, -1)}
    for it in items:
        if it.get("state") == "open":
            levels[str(int(it.get("priority") or 0))] += 1
    return {"projects": counts, "priority_levels": levels, "level10_warning": None,
            "done": [{"key": it["key"], "title": it.get("title"),
                      "evidence_kinds": [e.get("kind") for e in
                                         (it.get("evidence") or [])]}
                     for it in done[-10:]]}
