"""Compact text renderers for keeper results.

The API's ``?fmt=text`` responses and the CLI's default output both come from
here, so an agent sees exactly the same bytes whichever door it used.  ``json``
is always the fallback; every helper only summarises what the store returned.
"""
from __future__ import annotations

from .. import views
from . import jev_report
from .brief import brief_text

__all__ = [
    "ready_text", "show_text", "brief_text", "blocked_text", "alerts_text",
    "waves_text", "critical_text", "percent_text", "digest_text",
    "whoami_text", "snapshot_text", "result_text", "jev_report_text",
]


def ready_text(items, project=None, n=10, unblocks=None, owner=None, agent=False,
               server_items=False, needs_reconcile=None, in_progress=None,
               unknown=None, warnings=None, merged_count=None) -> str:
    """The brief; *unblocks* is the server's full-graph map (the ``items`` of a
    JSON ``ready`` reply are only the ready subset, so recounting there is 0).

    *server_items*: ``items`` is a ``ready`` reply, already filtered, ordered and
    capped by the keeper; print it as-is.  Re-filtering would re-check
    dependencies against the reply subset and drop items whose done dependency
    is not in it (PG-CLI-READY-FIX).  The offline snapshot path keeps the filter."""
    if server_items:
        parts = [ready_context_rows(items, unblocks or {})]
        if merged_count:
            parts.append(f"Merged awaiting close: {merged_count} (pg close-pending)")
            needs_reconcile = [row for row in needs_reconcile or () if not row.get("merged_on_default")]
        for title, rows in (("Needs reconcile", needs_reconcile),
                            ("In progress", in_progress), ("Unknown", unknown)):
            if rows:
                body = ready_context_rows(rows, unblocks or {})
                parts.append(title + ":\n" + "\n".join("  " + line for line in body.splitlines()))
        if warnings:
            details = []
            for warning in warnings:
                age = warning.get("age_seconds")
                details.append(f"{warning['project']}: age {str(age) + 's' if age is not None else 'unknown'}"
                               f"; {warning['reason']}")
            parts.append("WARNING: work index stale; " + " | ".join(details))
        return "\n\n".join(part for part in parts if part)
    merged = sum(item.get("state") == "open" and bool(item.get("merged_on_default"))
                 and (project is None or item.get("project") == project)
                 and (owner is None or item.get("owner") == owner) for item in items)
    text = views.brief(items, project=project, n=n, ub=unblocks, owner=owner, agent=agent)
    return f"{text}\n\nMerged awaiting close: {merged} (pg close-pending)" if merged else text


def _base_text(row: dict) -> str:
    base = row.get("base_sha")
    return f" | base {base}" if base else ""


def ready_context_rows(rows, ub) -> str:
    """:func:`views.brief_rows` plus each row's TASK-CONTEXT-GUARD ``context``
    (last 3 D-ids, ``STALE: why``) appended to the row's own line, so a parser
    that reads ``key | ...`` lines still sees one line per item."""
    if not rows:
        return ""
    lines = views.brief_rows(rows, ub).splitlines()
    if not any(isinstance(row.get("context"), dict) for row in rows):
        return "\n".join(lines)
    out = []
    for line, row in zip(lines, rows):
        ctx = row.get("context") or {}
        if ctx.get("linked_decisions"):
            line += " | " + ",".join(ctx["linked_decisions"][-3:])
        if ctx.get("stale"):
            line += " | STALE: " + ctx["stale"]
        if row.get("ready_status") == "needs_reconcile":
            line += " | NEEDS_RECONCILE: " + row["reason"]
        elif row.get("ready_status") == "in_progress":
            line += " | IN_PROGRESS: " + ", ".join(f"PR #{p}" for p in row["prs"])
        out.append(line + _base_text(row))
    return "\n".join(out)


def _incident_text(entry):
    url = f" ({entry['evidence']})" if entry.get("evidence") else ""
    return f"INCIDENT {entry['at']} {entry['author']} {entry['text']}{url}"


def show_text(info: dict) -> str:
    """One compact block for one item: fields, deps, unblocks, evidence."""
    deps = ", ".join(f"{d['key']}={d.get('state')}"
                     for d in info.get("depends_on") or []) or "-"
    unblocks = ", ".join(info.get("unblocks") or []) or "-"
    lines = [
        f"{info['key']} | {info.get('title', '')}",
        f"state {info.get('state')} | kind {info.get('kind')} | "
        f"track {info.get('track')} | prio {info.get('priority')} | "
        f"epoch {info.get('epoch')}",
        f"claimed_by {info.get('claimed_by') or '-'} | "
        f"delegate {info.get('delegate') or '-'} | "
        f"lease {info.get('lease_until') or '-'} | "
        f"reviewer {info.get('reviewer') or '-'}",
        f"deps {deps}",
        f"unblocks {unblocks}",
    ]
    evidence = info.get("evidence") or []
    if evidence:
        lines.append("evidence " + "; ".join(
            f"{e['kind']}{'✓' if e.get('verified') else '✗'}" + _ev_ref(e)
            for e in evidence))
    else:
        lines.append("evidence -")
    lines.extend(_incident_text(entry) for entry in info.get("incidents", ()))
    lines.extend(_context_lines(info))
    if info.get("host"):
        lines.append(f"host {info['host']}")
    if info.get("wait"):
        lines.append(f"wait {info['wait']}")
    if info.get("fixes") or info.get("fixed_by"):
        lines.append(f"fixes {info.get('fixes') or '-'} fixed_by "
                     f"{','.join(info.get('fixed_by') or []) or '-'}")
    model = " ".join(f"{n} {info[n]}" for n in ("layer", "role", "agent_id", "phase_kind")
                     if info.get(n))
    if model:
        lines.append(model)
    if info.get("writer_model") or info.get("seat_models"):
        seats = ",".join(
            f"{s.get('model')}:{s.get('verdict') if s.get('verdict') is not None else '-'}"
            for s in info.get("seat_models") or []) or "-"
        lines.append(f"models writer={info.get('writer_model') or '-'} seats={seats}")
    if info.get("description"):
        lines.append(f"desc {info['description']}")
    if info.get("design_ref"):
        lines.append(f"design_ref {info['design_ref']}")
    if info.get("done_criteria"):
        lines.append(f"done {info['done_criteria']}")
    reviews = ", ".join(f"{r.get('reviewer')}({r.get('family') or '-'})"
                        for r in info.get("reviews") or []) or "-"
    if info.get("review_waiver"):
        reviews += f" | waiver {info['review_waiver']}"
    lines.append(f"reviews {reviews}")
    if info.get("attempts"):
        line = "attempts " + "; ".join(
            f"{a['n']}:{a['exit_class']}" for a in info["attempts"])
        if info.get("attempt_cost") is not None:
            line += f" | cost {info['attempt_cost']}"
        lines.append(line)
    # RT-P1-JEV-SHADOW: the shadow block appears only when the card has rows,
    # so a card without them renders exactly as before.
    shadow = info.get("jev_shadow") or []
    if shadow:
        lines.append(_jev_summary(info.get("jev_agreement")))
        lines.extend(_jev_row_line(row) for row in shadow)
    return "\n".join(lines)


def _ev_ref(row) -> str:
    """``@<sha8>`` / ``@D-n`` / ``@<run>`` for an evidence row's ref, else ``""``."""
    ref = row.get("ref") if isinstance(row.get("ref"), dict) else {}
    for name in ("commit", "decision", "decision_id", "run_id"):
        if isinstance(ref.get(name), str) and ref[name]:
            return "@" + (ref[name][:8] if name == "commit" else ref[name])
    return ""


def _ctx_entry(entry) -> str:
    text = f"{entry.get('key')}={entry.get('state')}"
    return text + (f"({entry['reason']})" if entry.get("reason") else "")


def _context_lines(info: dict) -> list:
    """TASK-CONTEXT-GUARD lines; none when *info* carries no context keys."""
    if "work_exists" not in info:
        return []
    lines = []
    if any(e.get("reason") for e in info.get("dep_states") or []):
        lines.append("dep_reasons " + ", ".join(
            _ctx_entry(e) for e in info["dep_states"] if e.get("reason")))
    lines.append("dependents " + (", ".join(
        _ctx_entry(e) for e in info.get("dependents") or []) or "-"))
    sup = info.get("superseded_premises") or {}
    lines.append("decisions " + (", ".join(
        d + (f"(superseded by {sup[d]})" if d in sup else "")
        for d in info.get("linked_decisions") or []) or "-"))
    last = info.get("last_activity") or {}
    lines.append(f"last_activity {last.get('at') or '-'} {last.get('actor') or '-'}"
                 f" {last.get('type') or ''}".rstrip())
    work = info.get("work_exists") or {}
    commits, lanes = work.get("commits"), work.get("lanes")
    if commits is None:
        merged = "unknown"
    else:
        merged = "; ".join(
            f"{c['sha'][:8]} {c.get('date', '')[:10]}"
            + (f" PR#{c['merge']['pr']}" if (c.get("merge") or {}).get("pr") else "")
            for c in commits) or "-"
    lines.append(f"merged_on_default {merged} | open_lanes "
                 + ("unknown" if lanes is None else ", ".join(lanes) or "-"))
    if work.get("closed_pr_lanes"):
        lines.append("closed_pr_lanes " + ", ".join(
            f"{lane['branch']} PR#{lane['pr']}" for lane in work["closed_pr_lanes"]))
    if info.get("stale"):
        lines.append(f"STALE {info['stale']}")
    return lines


def _jev_summary(agreement) -> str:
    """One line: the agree/ok counters and the rate over ok rows (``-`` if none).

    *agreement* may be absent; its counters then read as zero.  ``stubs`` is the
    number of auto-mode placeholder rows kept out of the rate and kappa.
    """
    stats = agreement or {}
    ok = int(stats.get("ok") or 0)
    rate = stats.get("agreement_rate")
    rate_text = f"{float(rate):.2f}" if ok and rate is not None else "-"
    return (f"jev agree {int(stats.get('agree') or 0)}/{ok} (rate {rate_text}) "
            f"timeout {int(stats.get('timeout') or 0)} "
            f"unavailable {int(stats.get('unavailable') or 0)} "
            f"error {int(stats.get('error') or 0)} "
            f"stubs {int(stats.get('stub_count') or 0)}")


def _jev_row_line(row) -> str:
    """One row: the rules' answer, Jev's answer, their verdict and the outcome.

    The attempt part is dropped when the row has no attempt; ``agree``/``differ``
    come from the boolean ``agree`` (``-`` when it is None); a reason is shown
    only on a non-ok status.
    """
    line = f"jev {row.get('kind')}"
    if row.get("attempt") is not None:
        line += f" [a{row['attempt']}]"
    agree = row.get("agree")
    verdict = "agree" if agree is True else "differ" if agree is False else "-"
    rule = row.get("rule_answer")
    jev = row.get("jev_answer")
    outcome = row.get("outcome")
    status = row.get("status")
    line += (f" rule={rule if rule is not None else '-'} "
             f"jev={jev if jev is not None else '-'} {verdict} "
             f"{status if status is not None else '-'} "
             f"outcome={outcome if outcome is not None else '-'}")
    reason = row.get("reason")
    if status != "ok" and reason:
        line += f" ({reason})"
    return line


def jev_report_text(report: dict) -> str:
    """Text for a whole ``jev_report`` result; ``jev_report`` owns the layout."""
    return jev_report.render(report)


def blocked_text(blocked: dict) -> str:
    if not blocked:
        return "no blocked items"
    return "\n".join(f"{key} <- {', '.join(deps)}"
                     for key, deps in sorted(blocked.items()))


def _review_missing_text(row):
    return (f"review_missing {row['count']} since {row['since']} observed {row['observed_at']}"
            + ("" if row["complete"] else " (incomplete landing evidence)"))


def alerts_text(alerts: dict) -> str:
    lines = []
    if row := alerts.get("review_missing"):
        lines.append(_review_missing_text(row))
    for row in alerts.get("lease_expiring") or []:
        lines.append(f"lease {row['key']} by {row.get('claimed_by')} "
                     f"until {row.get('lease_until')}")
    for key in alerts.get("review_overdue") or []:
        lines.append(f"review_overdue {key}")
    for row in alerts.get("findings") or []:
        lines.append(f"finding {row.get('code')} {row.get('key') or '-'} "
                     f"{row.get('msg') or ''}".rstrip())
    for row in alerts.get("refusals") or []:
        lines.append(f"refusals {row['key']} x{row['count']}")
    for row in alerts.get("warnings") or []:
        lines.append(f"warning {row['code']} {row['key']}")
    if alerts.get("stalled"):
        lines.append("stalled true")
    hist = alerts.get("history") or {}
    if hist.get("findings") or hist.get("refusal_keys"):
        lines.append(f"history findings {hist.get('findings', 0)} "
                     f"refusal_keys {hist.get('refusal_keys', 0)} "
                     f"(older than {hist.get('window_s')}s or on closed items)")
    return "\n".join(lines) if lines else "no alerts"


def aliases_text(rows) -> str:
    return "\n".join(f"{r['old']} -> {r['new']}" for r in rows or []) \
        or "no aliases"


def apply_grants_text(data) -> str:
    rows = (data or {}).get("grants") or []
    return "\n".join(f"{r['principal']} | {r['project']} | granted by "
                     f"{r['granted_by']} {r['granted_at']}" for r in rows) \
        or "no apply grants"


def needs_you_text(rows) -> str:
    return "\n".join(
        f"{r['key']} | {r['title']} | {r['kind']} {r.get('wait') or '-'} | "
        f"unblocks {r['unblocks']} | prio {r['priority']}"
        for r in rows or []) or "nothing needs you"


def answers_text(rows) -> str:
    return "\n".join(
        f"{r['key']} | {r['decision_id']} | {r['done_at']} | {r['answer']}"
        + (f" | superseded_by {','.join(r['superseded_by'])}"
           if r.get("superseded_by") else "")
        for r in rows or []) or "no answers"


def waves_text(waves) -> str:
    return "\n".join(f"wave {i}: {', '.join(layer)}"
                     for i, layer in enumerate(waves or []))


def critical_text(path: dict) -> str:
    keys = path.get("keys") or []
    return (f"critical {path.get('hours', 0):g}h "
            f"{' -> '.join(keys) if keys else '-'}")


def percent_text(value) -> str:
    return f"{float(value or 0):.1f}%"


def digest_text(digest: dict) -> str:
    lines = [f"{name}: " + " ".join(
        f"{state}={counts.get(state, 0)}"
        for state in ("open", "claimed", "in_review", "done", "cancelled"))
        + (" stalled" if counts.get("stalled") else "")
        for name, counts in sorted((digest.get("projects") or {}).items())]
    for project, row in sorted((digest.get("review_missing") or {}).items()):
        lines.append(f"{project}: {_review_missing_text(row)}")
    for done in digest.get("done") or []:
        kinds = ",".join(done.get("evidence_kinds") or [])
        lines.append(f"done {done['key']} [{kinds}]")
    for waiver in digest.get("waivers") or []:
        state = f" ({waiver['state']})" if waiver.get("state") else ""
        lines.append(
            f"waiver {waiver['key']} {waiver.get('decision_id')}{state}")
    levels = {int(n): c for n, c in (digest.get("priority_levels") or {}).items() if c}
    if levels:
        lines.append("priority " + " ".join(
            f"{n}={levels[n]}" for n in sorted(levels, reverse=True)))
    warn = digest.get("level10_warning")
    if warn:
        lines.append(f"WARN level 10 holds {warn['open']} open items, more than the "
                     f"{warn['lanes_closed_7d']} lanes closed in the last 7 days")
    return "\n".join(lines) if lines else "empty"


def whoami_text(who: dict) -> str:
    projects = ",".join(who.get("projects") or []) or "-"
    return (f"{who.get('name')} | role {who.get('role')} | "
            f"projects {projects} | family {who.get('family') or '-'}")


def snapshot_text(snap: dict) -> str:
    items = snap.get("items") or []
    lines = [f"snapshot {len(items)} items | generated {snap.get('generated')} | "
             f"head {(snap.get('head') or '-')[:12]}"]
    lines.extend(f"{item['key']} {_incident_text(entry)}"
                 for item in items for entry in item.get("incidents", ()))
    return "\n".join(lines)


def flags_text(flags) -> str:
    """``FLAGGED seats_missing: <run ids>`` for the flags a merged close stored."""
    names = []
    for name, flag in sorted(flags.items()):
        runs = ",".join(flag.get("run_ids") or []) if isinstance(flag, dict) else ""
        names.append(f"{name}: {runs}" if runs else name)
    return "FLAGGED " + "; ".join(names)


def result_text(verb: str, result) -> str:
    """The smallest useful line for a write verb's result."""
    if isinstance(result, dict):
        if verb in ("claim_batch", "heartbeat_batch"):
            return "\n".join(
                f"{row['key']} refused {row['error']}: {row['msg']}" if "error" in row
                else f"{row['key']} epoch {row['epoch']} lease {row['lease_until']}" + _base_text(row)
                for row in result["results"])
        if "created" in result:
            text = f"created {len(result['created'])} items"
            for refusal in result.get("refused") or []:
                text += f"\nrefused {refusal['key']}: {refusal['code']}: {refusal['message']}"
            for warning in result.get("warnings") or []:
                text += f" | warning: {warning}"
            return text
        if verb == "claim":
            return (f"{result.get('key')} claimed epoch {result.get('epoch')} "
                    f"lease {result.get('lease_until')}"
                    + _base_text(result))
        if verb == "verdict":
            if result.get("state") == "done":
                return "done (2/2)"
            if result.get("state") == "in_review":
                passed = int(result.get("reviews_passed") or 0)
                return (f"{passed}/2 passed — waiting for a second reviewer "
                        "of another family")
            return f"{result.get('key')} {result.get('state')}"
        if verb == "whoami":
            return whoami_text(result)
        if verb == "close_merged":
            flags = f" {flags_text(result['flags'])}" if result.get("flags") else ""
            if result.get("would_close"):
                return f"{result['key']} would close ({result['state']} -> {result['next_state']}){flags}"
            if flags:
                return f"{result['key']} {result['state']}{flags}"
        if "state" in result:
            return f"{result.get('key')} {result.get('state')}"
        if "key" in result:
            text = f"{result['key']} ok"
            if verb == "edit_definition":
                text += "".join(f"\n{warning}" for warning in result.get("warnings") or [])
            return text
        if "expired" in result:
            return (f"reaped {len(result.get('expired') or [])} expired, "
                    f"{len(result.get('overdue') or [])} overdue")
    return str(result)


def progress_text(data) -> str:
    """PROGRESS-PANEL text: one block per project, one line per phase."""
    lines = []
    for p in (data or {}).get("projects") or []:
        st = p.get("states") or {}
        lines.append(
            f"{p['project']} | {p['pct_count']}% ({p['done']}/{p['total']}) | "
            f"{p['pct_hours']}% h, {p['hours_left']} h left | "
            f"open {st.get('open', 0)} claimed {st.get('claimed', 0)} "
            f"in_review {st.get('in_review', 0)} | operator {p['operator_open']} | "
            f"updated {p.get('last_update') or '-'}")
        for ph in p.get("phases") or []:
            lines.append(f"  {ph['phase']} | {ph['pct_count']}% ({ph['done']}/{ph['total']})"
                         f" | {ph['hours_left']} h left")
        for r in p.get("running") or []:
            lines.append(f"  running {r['key']} | {r.get('owner') or '-'} | {r['state']}"
                         f" | model {r.get('model') or 'unknown'}")
    total = (data or {}).get("total")
    if total:
        lines.append(f"total | {total['pct_count']}% ({total['done']}/{total['total']}) | "
                     f"{total['hours_left']} h left")
    return "\n".join(lines) or "no items"
