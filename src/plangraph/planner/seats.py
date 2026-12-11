"""Review seats per writer part and the ``diff_ref`` card check (split from routing.py)."""
from __future__ import annotations

import os
import re
from collections.abc import Mapping

from plangraph.routing_errors import SpawnRefused

#: A git revision the inline-diff path accepts: no option-looking or spaced refs.
_REF_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._/~^@{}-]{0,199}$")


def smart_review_legs():
    """Rule 3.66(f10) smart review legs, in family preference order."""
    from .legs import CLAUDE_FALLBACKS, REVIEW_ARGON, REVIEW_ARGON_LOW, REVIEW_HYDROGEN, REVIEW_NEON

    return REVIEW_HYDROGEN, REVIEW_ARGON, REVIEW_ARGON_LOW, REVIEW_NEON, *CLAUDE_FALLBACKS


def weak_review_slots(legs):
    """Each required family slot, with its allowed legs in preference order."""
    from .legs import REVIEW_REQUIRED, REVIEW_SEAT_SUBSTITUTES

    by_id = {leg.id: leg for leg in legs}
    return tuple(tuple(by_id[i] for i in (primary, *REVIEW_SEAT_SUBSTITUTES[primary]) if i in by_id)
                 for primary in REVIEW_REQUIRED)


def complete_weak_review_pair(legs):
    """Return both required seats, each from its slot leg or substitute (D-7192), or no pair."""
    slots = weak_review_slots(legs)
    return tuple(slot[0] for slot in slots) if all(slots) else ()


def required_review_pair(legs, skipped, writers):
    """Choose the required pair and keep only the alternates belonging to those two slots."""
    from .legs import REVIEW_SUBQ

    seats = []
    slots = weak_review_slots(legs)
    ordered = [leg for slot in slots for leg in slot]
    subq_blocked = any(row.get('leg') == REVIEW_SUBQ and
                       any(marker in str(row.get('reason', '')).lower()
                           for marker in ('limit', 'quota', 'cap', 'timeout', 'timed out'))
                       for row in skipped)
    for slot in slots:
        if not slot:
            continue
        if slot[0].family == 'deepseek' and not subq_blocked:
            continue
        seats.append(slot[0])
    coverage = tuple({'leg': seat.id, 'covers': sorted(writers)} for seat in seats)
    return ordered, seats, coverage


def muse_seat(legs):
    """The Muse seat of a review path (go leg, Meta leg as fallback), or none when no Muse leg is routed (D-7192)."""
    from .legs import REVIEW_MUSE, REVIEW_SEAT_SUBSTITUTES

    by_id = {leg.id: leg for leg in legs}
    return tuple(by_id[i] for i in (REVIEW_MUSE, *REVIEW_SEAT_SUBSTITUTES[REVIEW_MUSE]) if i in by_id)[:1]


def uses_smart_review(card, writers, *, protected):
    """Keep the other GPT-head policy and the protected review paths in force."""
    return (not protected and not card.get("witness_required")
            and ("openai" not in writers or "anthropic" in writers) and card.get("effort_decision") != "D-6804")


def pick_native_review_seats(ordered, writers, *, high, smart_first):
    """Select the (f10) smart seat or pair after route admission has fenced the writers."""
    from .legs import CLAUDE_FALLBACKS, REVIEW_HYDROGEN

    if smart_first:
        by_id = {leg.id: leg for leg in ordered}
        primary = (REVIEW_HYDROGEN if "anthropic" in writers
                   else next((i for i in CLAUDE_FALLBACKS if i in by_id), CLAUDE_FALLBACKS[0]))
        smart = tuple(by_id[i] for i in dict.fromkeys((primary, *smart_review_legs())) if i in by_id)
        pair = complete_weak_review_pair(ordered)
        selected = (smart[:1] + muse_seat(ordered) if smart else ()) if primary in by_id or not pair else pair
        if selected:
            order = tuple(dict.fromkeys(leg.id for leg in (*selected, *smart, *ordered)))
            coverage = tuple({"leg": leg.id, "covers": sorted(writers)} for leg in selected)
            return [by_id[i] for i in order], list(selected), coverage, (), (
                "smart_review_weak_pair" if selected == pair
                else "smart_review_seat" if len(selected) == 1 else "smart_review_muse_seat")

    seats, coverage, open_parts = pick_seats(ordered, writers, high=high)
    required = {leg.id for leg in complete_weak_review_pair(ordered)}
    missing = [leg for leg in ordered if leg.id in required and leg not in seats
               and seat_family(leg.family) not in {seat_family(s.family) for s in seats}]
    return ordered, [*seats, *missing], (*coverage, *(
        {"leg": leg.id, "covers": sorted(writers - {seat_family(leg.family)})} for leg in missing)), open_parts, None

def _valid_diff_path(path):
    """Repo-relative diff pathspec with no option injection or traversal."""
    if not isinstance(path, str) or not path or any(ord(c) < 32 or 127 <= ord(c) < 160 for c in path):
        return False
    if path[0] in ("-", "/", "\\", ":") or (len(path) >= 2 and path[1] == ":" and path[0].isalpha()):
        return False
    if os.path.isabs(path):
        return False
    parts = re.split(r"[/\\]", path)
    return ".." not in parts


def _check_diff_ref(ref):
    """``card["diff_ref"]`` = ``{"repo": <absolute path>, "base": <rev>, "head": <rev>, ["paths": [...]]}``."""
    if (not isinstance(ref, Mapping)
            or not {"repo", "base", "head"} <= set(ref)
            or not set(ref) <= {"repo", "base", "head", "paths"}
            or not all(isinstance(ref[k], str) for k in ("repo", "base", "head"))
            or not os.path.isabs(ref["repo"])
            or not _REF_RE.match(ref["base"]) or not _REF_RE.match(ref["head"])):
        raise SpawnRefused('diff_ref must be {"repo": absolute path, "base": rev, "head": rev}')
    if "paths" in ref:
        paths = ref["paths"]
        if (not isinstance(paths, (list, tuple)) or not paths
                or not all(_valid_diff_path(p) for p in paths)):
            raise SpawnRefused("diff_ref paths must be a non-empty list of repo-relative paths")


def seat_family(family):
    """Keeper family of a leg or writer family (review/family.py: claude=anthropic, gpt=openai, qwen=alibaba)."""
    from plangraph.review.family import _family_key
    return _family_key(family)


def claude_writer_fence(role, writer_set):
    """D-3605: a claude/anthropic writer part fences every claude-family review leg (the Haiku leg)."""
    # D-2511: a seat family must differ from every writer family, so all claude-family legs are fenced.
    return {"claude"} if role == "review" and "anthropic" in {seat_family(w) for w in writer_set} else set()


def writer_parts(writer_families):
    """Keeper families of the writer parts; an unknown writer refuses (``writer_key``, fail closed)."""
    from plangraph.review.family import FamilyError, writer_key
    try:
        return {writer_key(w) for w in writer_families if str(w or "").strip()}
    except FamilyError as exc:
        raise SpawnRefused(str(exc)) from None


def family_spellings(families, legs):
    """``families`` plus every leg family that is one of them for the keeper (claude/anthropic, gpt/openai)."""
    keys = {seat_family(f) for f in families}
    return set(families) | keys | {leg.family for leg in legs if seat_family(leg.family) in keys}


def pick_seats(ordered, writer_families, *, high):
    """Seats covering every writer part (DECISIONS 3.2, keeper ``coverage.uncovered``).

    A part (writer family) is covered by ``need`` distinct seat families other
    than its own (1 standard, 2 high); a high part also needs one non-Claude
    family other than its own.  A seat may share a family with ANOTHER writer
    (D-3084).  Seats are taken in route order, one per family, only while they
    help cover an open part; at least two families are always picked.  Returns
    ``(seats, coverage, open_parts)``.
    """
    from plangraph.keeper.coverage import uncovered
    writers = sorted({seat_family(w) for w in writer_families if w})
    need = 2 if high else 1
    seats, families = [], []
    for leg in ordered:
        fam = seat_family(leg.family)
        if fam in families or (writers and all(fam == w for w in writers)):
            continue
        open_parts = uncovered(writers, families, need=need, sensitive=high)
        if len(families) >= 2 and not any(fam != w for w in open_parts):
            continue
        seats.append(leg)
        families.append(fam)
        if len(families) >= 2 and not uncovered(writers, families, need=need, sensitive=high):
            break
    coverage = tuple({"leg": leg.id, "covers": [w for w in writers if w != seat_family(leg.family)]}
                     for leg in seats)
    return seats, coverage, uncovered(writers, families, need=need, sensitive=high)


def head_writer_families(card):
    """Families named by the ``Writer`` trailer(s) of the head commit of ``card["diff_ref"]``.

    Empty without a ``diff_ref`` or a trailer. A trailer naming an unknown writer refuses (fail
    closed, like ``writer_parts``): the head's writer must never review its own work.
    """
    ref = card.get("diff_ref") if isinstance(card, Mapping) else None
    if ref is None:
        return []
    if isinstance(ref, Mapping) and "repo_id" in ref and "repo" not in ref:
        # A registered-repository ref ({repo_id, base_sha, head_sha}) is resolved only by the Rust server, which adds the trailer families to writer_families (launch::with_head_writers).
        return []
    _check_diff_ref(ref)
    import subprocess

    def git(*args):
        try:
            return subprocess.run(["git", "-C", ref["repo"], *args], stdin=subprocess.DEVNULL, capture_output=True,
                                  text=True, encoding="utf-8", errors="replace", timeout=30, check=False)
        except (OSError, subprocess.TimeoutExpired) as exc:
            raise SpawnRefused(f"cannot read the Writer trailer of {ref['head'][:12]}: {type(exc).__name__}") from None
    # One commit: a path, a range (a..b), a negation or a missing revision is not a head to read.
    sha = git("rev-parse", "--verify", "--quiet", "--end-of-options", ref["head"] + "^{commit}")
    resolved = sha.stdout.strip()
    if sha.returncode != 0 or len(resolved) not in (40, 64) or not all(c in "0123456789abcdef" for c in resolved):
        # An unreadable head is not an absent trailer: the head's writer could not be excluded.
        raise SpawnRefused(f"cannot read the Writer trailer of {ref['head'][:12]}: not a single commit")
    proc = git("log", "-1", "--no-color", "--format=%(trailers:key=Writer,valueonly,unfold)", resolved, "--")
    if proc.returncode != 0:
        raise SpawnRefused(f"cannot read the Writer trailer of {ref['head'][:12]}: git exit {proc.returncode}")
    out = proc.stdout
    # "Writer: <model> <session> (<note>)": the model is the first word.
    models = [line.split()[0] for line in out.splitlines() if line.strip()]
    from plangraph.review.family import FamilyError, writer_key
    families = []
    for model in models:
        try:
            writer_key(model)
        except FamilyError:
            raise SpawnRefused(f"unknown writer in Writer trailer of {ref['head'][:12]}: {model[:64]}") from None
        families.append(model)
    return families


TWO_FAMILIES_UNAVAILABLE = "two distinct review families unavailable"


def plan_refusal_reason(plan):
    """The refusal reason of a plan with an error.

    A two-family refusal also names the seated families and, per missing family, its first
    skipped leg with the skip reason, so the caller knows what to wait for instead of
    respawning the same review."""
    error = plan.error
    if error != TWO_FAMILIES_UNAVAILABLE:
        return error
    from plangraph.planner.legs import DEFAULT_LEGS, EXPLICIT_LEGS
    table = {leg.id: leg for leg in (*DEFAULT_LEGS, *EXPLICIT_LEGS, *plan.legs, *plan.review_seats)}
    seated = list(dict.fromkeys(seat_family(leg.family) for leg in plan.review_seats))
    missing = {}
    for row in plan.skipped:
        leg = table.get(row.get("leg"))
        family = seat_family(leg.family) if leg is not None else None
        if family and family not in seated:
            missing.setdefault(family, f"{family} ({leg.id}: {str(row.get('reason') or 'skipped')[:120]})")
    return (f"{error}: seated {', '.join(seated) or 'none'}; "
            f"missing {', '.join(missing.values()) or 'no other review family in the leg table'}")


def with_head_writers(card, role, families):
    """``families`` plus the head ``Writer`` trailer families of a review card (each once): the one
    set used for planning, launch headers and the run record."""
    families = list(families)
    if role == "review":
        families += [f for f in head_writer_families(card) if f not in families]
    return families
