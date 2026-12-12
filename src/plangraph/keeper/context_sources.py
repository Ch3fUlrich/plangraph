"""Outside facts for an item's task context (TASK-CONTEXT-GUARD, D-3215).

Two read-only sources, both best effort (a failure means "not known", never a
crash, and an unknown never refuses a claim):

* git: commits on the project's target ref whose ``Plan-Item`` trailer names
  the key, the merge (PR) that brought the newest one in, and unmerged
  branches whose name carries the item id (open lanes / PR heads).
* decisions: the D-NNN rows of the configured decisions log that name the key,
  and which decisions a later row supersedes, corrects or withdraws.

The git side reuses :class:`GitAdapter`'s argument-list runner (bounded
timeout, no shell), ref validation and rate-limited fetch.  Keys are checked
against a strict character set before they reach a git argument.
"""
from __future__ import annotations

import collections
import json
import re
import subprocess
import threading
import time
from urllib.parse import urlsplit

from . import timing
from .errors import Refused
from .evidence_decisions import (DecisionsAdapter, DecisionsUnreadable, _decision_cell,
                                 decision_book, decisions_naming, superseded_map)
from .evidence_git import REVERT_GREP, delivery_revert, is_first_parent_merge, plan_items, trailer_entries, valid_ref
from .evidence_types import valid_commit_ref

__all__ = ["plan_item_commits", "open_lanes", "pr_merge_of", "decision_ids", "decision_book", "decision_texts",
           "decisions_naming", "superseded_map", "DecisionsUnreadable", "COMMIT_LIMIT"]

COMMIT_LIMIT = 5
_LANE_LIMIT = 5
_REF_COUNT = 5000
_GREP_WINDOW = COMMIT_LIMIT * 4
_KEY_RE = re.compile(r"^[A-Za-z0-9_.-]+(?::[A-Za-z0-9_.-]+)?\Z")
_MERGE_BODY_ITEM = re.compile(r"^Plan-Item:[ \t]*([A-Za-z0-9_.-]+(?::[A-Za-z0-9_.-]+)?)[ \t]*$", re.I | re.M)
_PR_RE = re.compile(r"#(\d+)")
_PR_SUFFIX_RE = re.compile(r"\(#([1-9][0-9]*)\)\Z")
MERGE_REPO_LINE = re.compile(
    r"[ \t]*Merge-Repo:[ \t]*([A-Za-z0-9_.-]+)"
    r"(?:[ \t]+([a-fA-F0-9]{40}|#[1-9][0-9]*))?[ \t]*")
_DID_RE = re.compile(r"(?<![\w-])[Dd]-0*(\d{1,6})(?!\d)")


def decision_ids(*texts) -> list:
    """The ``D-NNN`` ids cited in *texts*, canonical and sorted by number."""
    found = set()
    for text in texts:
        if isinstance(text, str):
            found.update(int(n) for n in _DID_RE.findall(text))
    return [f"D-{n}" for n in sorted(found)]


def subject_pr(subject):
    """Read the trailing canonical PR number, falling back to the first reference."""
    text = subject.strip()
    match = _PR_SUFFIX_RE.search(text) or _PR_RE.search(text)
    return int(match[1]) if match else None


# ------------------------------------------------------------------ git
def _repo_ref(git, project):
    if git is None:
        return None, None
    try:
        repo = git.repo_path(project)
        ref = git.repo_ref(project) if repo else None
    except Exception:
        return None, None
    if not repo or not ref or not valid_ref(ref):
        return None, None
    return repo, ref


_PURE_CACHE_CAP = 40000
_PURE_CACHE_LOCK = threading.Lock()
_HEX_ID = r"[0-9a-fA-F]{40}(?:[0-9a-fA-F]{24})?"
# A revision made only of full object ids is immutable; a ref name is not.
_PURE_REV = re.compile(rf"\^?{_HEX_ID}(?:\^\d*)?(?:\.\.\.?{_HEX_ID}(?:\^\d*)?)?\Z")
_PURE_COMMANDS = {"merge-base", "show", "rev-list"}
_PURE_OPTIONS = {"--is-ancestor", "--end-of-options", "--parents", "--no-show-signature", "-s", "-n1",
                 "--first-parent", "--merges", "--reverse", "--ancestry-path"}


def _pure_answer(args):
    """Whether git's answer for *args* can never change: only full object ids as revisions."""
    if not args or args[0] not in _PURE_COMMANDS or (args[0] == "merge-base" and "--is-ancestor" not in args):
        return False
    revisions = 0
    for arg in args[1:]:
        if arg.startswith("--format=") or arg in _PURE_OPTIONS:
            continue
        if not _PURE_REV.match(arg):
            return False
        revisions += 1
    return revisions > 0


def _pure_cache(git):
    """The adapter's bounded answer cache; ``None`` for an object that cannot hold one."""
    try:
        return git.__dict__.setdefault("_context_pure_git", collections.OrderedDict())
    except AttributeError:
        return None


def _git(git, repo, args):
    """``(returncode, stdout)``; ``(None, None)`` when git could not run.

    Answers about full object ids are kept (a failure or timeout never is; a
    ``--is-ancestor`` "no" is an answer, any other non-zero code is not).
    """
    key = (str(repo), tuple(args))
    cache = _pure_cache(git) if _pure_answer(args) else None
    if cache is not None:
        with _PURE_CACHE_LOCK:
            if key in cache:
                cache.move_to_end(key)
                return cache[key]
    try:
        proc = git._run(repo, args)
    except Exception:
        return None, None
    out = proc.stdout if isinstance(proc.stdout, str) else None
    answer = proc.returncode, out
    if cache is not None and out is not None and (
            proc.returncode == 0 or (proc.returncode == 1 and args[0] == "merge-base")):
        with _PURE_CACHE_LOCK:
            cache[key] = answer
            while len(cache) > _PURE_CACHE_CAP:
                cache.popitem(last=False)
    return answer


def _ok(git, repo, args):
    code, out = _git(git, repo, args)
    return out if code == 0 else None


def _ere(text):
    """*text* as a POSIX ERE literal (``re.escape`` would also escape ``-``)."""
    return re.sub(r"([.^$*+?()\[\]{}|\\])", r"\\\1", text)


def _split(key):
    """``(project, bare id)`` of a well-formed key, else ``(None, None)``."""
    if not isinstance(key, str) or not _KEY_RE.fullmatch(key):
        return None, None
    project, _, bare = key.rpartition(":")
    return (project or None), bare


def _cancelled_delivery(git, repo, candidates, reverts):
    cancelled = set()
    for sha, (target, names) in reverts.items():  # Descendants precede their ancestors.
        if sha in cancelled:
            continue
        parents = _ok(git, repo, ["rev-list", "--parents", "-n1", "--end-of-options", target]) if target else None
        if parents:
            commit, *previous = parents.split()
            if not previous:
                cancelled.add(commit)
                continue
            removed = _ok(git, repo, ["rev-list", "--end-of-options", commit, f"^{previous[0]}"])
            if removed is not None:
                cancelled.update(removed.split())
                continue
        for commit, keys in candidates.items():
            if names.intersection(keys) and _git(
                    git, repo, ["merge-base", "--is-ancestor", "--end-of-options", commit, sha])[0] == 0:
                cancelled.add(commit)
    return cancelled


def _work_record(record):
    """Decode a new immutable commit record for the index."""
    sha, parents, date, subject, message = record.split("\x1f", 4)
    parents = parents.split()
    revert = delivery_revert(message)
    full, partial, trailed = [], [], []
    if revert is None:
        for label, value in trailer_entries(message):
            if label.lower() == "plan-item":
                full.append(value)
            elif label.lower() == "plan-item-part":
                partial.append(value)
        trailed = list(full)
        if len(parents) > 1:
            full = list(dict.fromkeys([*full, *_MERGE_BODY_ITEM.findall(message.partition("\n")[2])]))
    return sha, parents, date, subject, full, partial, revert, trailed


def _work_log(git, repo, refs, target, previous):
    """Keep old commit records and read only history outside the previous ref tips."""
    if refs is None or target is None:
        return None
    heads = {target, *refs.values()}
    old_heads, old_records = previous or (set(), {})
    if heads == old_heads:
        return heads, old_records
    # Previous refs may have been garbage collected after a force-push.
    excluded = [f"^{sha}" for sha in sorted(old_heads & old_records.keys())]
    args = ["log", "--all", "--date-order", "--no-show-signature",
            "--format=%H%x1f%P%x1f%cI%x1f%s%x1f%B%x1d", "--end-of-options", target]
    out = _ok(git, repo, args + excluded) if excluded else None
    if out is None:
        out = _ok(git, repo, args)
        old_records = {}
    if out is None:
        return None
    records = {}
    for raw in out.split("\x1d"):
        record = raw.strip("\n")
        if record.count("\x1f") >= 4 and valid_commit_ref(record.split("\x1f", 1)[0]):
            parsed = _work_record(record)
            records[parsed[0]] = parsed
    for sha, record in old_records.items():
        records.setdefault(sha, record)
    return heads, records


_WORK_INDEX_CACHE_LOCK = threading.Lock()


def work_index(git, project, *, fresh=False, incremental=False):
    """One cached origin-refreshed snapshot; no item-dependent subprocesses.

    Read all commit trailers and topology together, including hosted open PR
    heads. Fresh reads revalidate the complete log. The merge-close scan may
    reuse immutable commit history when current fetched refs attest PR heads.
    """
    repo, ref = _repo_ref(git, project)
    if repo is None:
        return None
    cache = getattr(git, "_context_work_index", {})
    cache_key = (repo, ref)
    hit = cache.get(cache_key)
    if not fresh and hit and time.monotonic() - hit[0] < _REFS_TTL:
        return hit[1]
    step = f"work index for {project}"
    timing.check_io_deadline(step)
    problems = []
    verified_at = (hit[1].get("verified_at") if hit else None)
    prs = None
    origin = _ok(git, repo, ["remote", "get-url", "origin"]) or ""
    # Always observe this fetch's result, including for remote-tracking refs.
    if origin:
        if _ok(git, repo, ["fetch", "--no-tags", "origin"]) is None:
            problems.append("origin fetch failed or timed out")
        else:
            verified_at = time.time()
        branch = ref.removeprefix("refs/heads/").removeprefix("refs/remotes/")
        remote_ref = "refs/remotes/origin/" + branch.removeprefix("origin/")
        if _ok(git, repo, ["rev-parse", "--verify", "--end-of-options", remote_ref]):
            ref = remote_ref
        else:
            problems.append("origin target ref unavailable")
    origin_stale = bool(problems)
    prs_expected = bool(_github_repo(origin.strip()))
    if prs_expected:
        try:
            proc = subprocess.run(
                ["gh", "pr", "list", "--state", "open", "--limit", "10000",
                 "--json", "number,headRefOid,headRefName"], cwd=repo,
                capture_output=True, text=True, timeout=timing.io_timeout(30), check=False)
            value = json.loads(proc.stdout) if proc.returncode == 0 else None
            if isinstance(value, list) and len(value) < 10000 and all(
                    isinstance(p, dict) and type(p.get("number")) is int
                    and p["number"] > 0 and valid_commit_ref(p.get("headRefOid"))
                    for p in value):
                prs = value
                if prs:
                    if _ok(git, repo, ["fetch", "--no-tags", "origin", *[
                            f"+refs/pull/{p['number']}/head:refs/keeper/pull/{p['number']}/head"
                            for p in prs]]) is None:
                        prs = None
                        problems.append("PR head fetch failed or timed out")
        except (OSError, ValueError, subprocess.TimeoutExpired):
            pass
        if prs is None and not problems:
            problems.append("open PR inventory unavailable")
    refs_out = _ok(git, repo, ["for-each-ref", "--format=%(refname) %(objectname)"])
    target = _ok(git, repo, ["rev-parse", "--verify", "--end-of-options", ref])
    target = (target or "").strip()
    refs = dict(line.split(" ", 1) for line in refs_out.splitlines()) if refs_out is not None else None
    previous = hit[1].get("_log") if incremental and hit else None
    log = _work_log(git, repo, refs, target or None, previous)
    timing.check_io_deadline(step)
    if log is None:
        if not origin:
            return None
        origin_stale = True
        problems.append("repository index unavailable")
    records, reverts, partial, trailed = {}, {}, {}, {}
    for sha, parents, date, subject, trailers, parts, revert, parsed in (log[1].values() if log else ()):
        if revert is not None:
            reverts[sha] = revert
        if parsed:
            trailed[sha] = frozenset(name.strip() for name in parsed)
        if parts:
            partial[sha] = parts
        records[sha] = (parents, {"sha": sha, "date": date, "subject": subject}, trailers)

    if prs is not None and any(
            p["headRefOid"] not in records
            or (incremental and (refs or {}).get(f"refs/keeper/pull/{p['number']}/head") != p["headRefOid"])
            for p in prs):
        prs = None
        problems.append("PR head commit unavailable")
    merged = commit_ancestors(records, target)
    # Annotate introducing merges once from the same refreshed target topology.
    chain, cursor = [], (target or "").strip()
    while cursor in records:
        chain.append(cursor)
        parents = records[cursor][0]
        cursor = parents[0] if parents else None
    seen = set()
    for landing in reversed(chain):
        parents, commit, _ = records[landing]
        todo, introduced = [landing], []
        while todo:
            sha = todo.pop()
            if sha in seen:
                continue
            seen.add(sha)
            introduced.append(sha)
            todo.extend(records.get(sha, ([],))[0])
        if len(parents) > 1:
            pr = subject_pr(commit["subject"])
            merge = {"sha": landing, "subject": commit["subject"], "pr": pr}
            own_pr = len(parents) == 2 and pr
            for sha in introduced:
                if sha in records and (sha != landing or own_pr):
                    records[sha][1]["merge"] = merge
    commits, pulls, parts = {}, {}, {}
    active = {sha: [*row[2], *partial.get(sha, ())] for sha, row in records.items()
              if sha in merged and (row[2] or sha in partial)}
    cancelled = _cancelled_delivery(git, repo, active, {s: r for s, r in reverts.items() if s in merged})
    for sha, (_, commit, names) in records.items():
        if sha in merged and sha not in cancelled:
            for name in names:
                commits.setdefault(name.strip(), []).append(commit)
            if (commit.get("merge") or {}).get("pr"):
                for name in partial.get(sha, ()):
                    parts.setdefault(name.strip(), []).append(commit["merge"])
    for pr in prs or []:
        for sha in commit_ancestors(records, pr["headRefOid"]) - merged:
            for name in records.get(sha, ([], {}, []))[2]:
                pulls.setdefault(name.strip(), []).append(pr["number"])
    branches = []
    for name, sha in (refs or {}).items():
        if name.startswith(("refs/heads/", "refs/remotes/")) and sha not in merged:
            branches.append(name.removeprefix("refs/heads/").removeprefix("refs/remotes/"))
    prs_unverified = prs_expected and (prs is None or origin_stale)
    previous_prs = hit[1].get("last_verified_prs") if hit and prs_expected else None
    verified_prs = pulls if prs is not None and not prs_unverified else None
    result = {"commits": commits, "parts": parts, "prs": verified_prs,
              # Names a commit carries as a parsed Plan-Item trailer (a merge body match is not one).
              "trailed": trailed,
              "last_verified_prs": verified_prs if verified_prs is not None else previous_prs,
              "prs_unverified": prs_unverified,
              "branches": branches, "order": {sha: i for i, sha in enumerate(records)},
              "revision_order": sorted(records),
              "merged_history": {sha: (parents, commit if sha not in cancelled and sha not in reverts else None)
                             for sha, (parents, commit, _) in records.items() if sha in merged},
              "stale": bool(problems), "origin_stale": origin_stale,
              "reason": "; ".join(problems),
              "verified_at": verified_at, "target": target, "ref": ref, "_log": log}
    timing.check_io_deadline(step)
    with _WORK_INDEX_CACHE_LOCK:
        cache = getattr(git, "_context_work_index", {})
        cache[cache_key] = (time.monotonic(), result)
        git._context_work_index = cache
    return result


_REFRESHING = set()
_REFRESH_LOCK = threading.Lock()


def work_index_expired(git, project):
    """True when *project*'s index was never built or is older than the ready read's TTL."""
    repo, ref = _repo_ref(git, project)
    if repo is None:
        return False
    hit = getattr(git, "_context_work_index", {}).get((repo, ref))
    return hit is None or time.monotonic() - hit[0] >= _REFS_TTL


def work_index_cached(git, project):
    """The ready read's index: never rebuilt inside a request once one exists.

    ``work_index`` fetches origin, lists open PRs (``gh``, up to 30 s) and walks
    ``git log --all``: 24 s held under the keeper lock on the live plan, and the
    10 s cache expired between any two reads, so every ``ready`` paid it.  A read
    now serves the last built index whatever its age and starts ONE background
    rebuild when it is older than ``_REFS_TTL``; only the very first read after a
    start (nothing to serve) builds in the request.  ``verified_at`` still
    carries the index's age, so a stale answer says so.
    """
    repo, ref = _repo_ref(git, project)
    if repo is None:
        return work_index(git, project)         # no repo: answers at once
    key = (repo, ref)
    hit = getattr(git, "_context_work_index", {}).get(key)
    if hit is None:
        return work_index(git, project)
    age = time.monotonic() - hit[0]
    if age >= _REFS_TTL:
        # The served index says it is expired, so the reader can warn.
        served = dict(hit[1], refreshing=True, built_age_s=int(age))
        with _REFRESH_LOCK:
            if key in _REFRESHING:
                return served
            _REFRESHING.add(key)

        def refresh():
            try:
                work_index(git, project, fresh=True)
            except Exception:           # the old index keeps serving
                pass
            finally:
                with _REFRESH_LOCK:
                    _REFRESHING.discard(key)
        threading.Thread(target=refresh, name="work-index-refresh",
                         daemon=True).start()
        return served
    return hit[1]


def indexed_open_pulls(indexes, key, project, *, cached=False):
    """Match exact trailers across repositories; bare IDs belong to their own project."""
    _, bare = _split(key)
    pulls = set()
    for name, index in indexes.items():
        prs = (index or {}).get("last_verified_prs" if cached else "prs") or {}
        pulls.update(prs.get(key, ()))
        if name == project:
            pulls.update(prs.get(bare, ()))
    return sorted(pulls)


def commit_ancestors(history, head):
    """Walk included commit parents, stopping when the index has no record."""
    seen, todo = set(), [head]
    while todo:
        sha = todo.pop()
        if sha in seen:
            continue
        seen.add(sha)
        todo.extend(history.get(sha, ((),))[0])
    return seen


def indexed_parts(index, key):
    """The distinct PR merges that brought in a partial item trailer."""
    _, bare = _split(key)
    if index is None or bare is None:
        return []
    parts = index.get("parts", {})
    return list({part["sha"]: part for name in (key, bare) for part in parts.get(name, ())}.values())


def indexed_work(index, key, *, limit=COMMIT_LIMIT, trailers_only=False):
    """Resolve full/bare trailers and lane names without I/O.

    ``trailers_only`` drops commits that name the key only in a merge-message body,
    before the limit applies.
    """
    if index is None or index.get("origin_stale"):
        return {"commits": None, "lanes": None, "prs": None}
    _, bare = _split(key)
    if bare is None:
        return {"commits": [], "lanes": [], "prs": []}
    names = (key, bare) if key != bare else (key,)
    commits = {c["sha"]: c for name in names
               for c in index["commits"].get(name, [])}
    prs = index["prs"]
    if trailers_only:
        trailed = index.get("trailed", {})
        commits = {sha: c for sha, c in commits.items() if trailed.get(sha, frozenset()) & {*names}}
    ordered = sorted(commits.values(), key=lambda c: index.get("order", {}).get(c["sha"], 0))
    return {"commits": ordered[:limit],
            "lanes": [b for b in index["branches"] if bare.lower() in b.lower()],
            "prs": sorted({p for name in names for p in prs.get(name, [])})
            if prs is not None else None}


def plan_item_commits(git, project, key, *, fetch=True, limit=COMMIT_LIMIT, head=None):
    """Commits with a ``Plan-Item: <key>`` trailer, newest first, optionally at a pinned head.

    Returns None when unknown. A finite limit bounds the tagged candidates;
    ``limit=None`` returns the whole matching history and annotates every merge.
    The parsed trailer must match exactly after the git message prefilter.
    """
    repo, ref = _repo_ref(git, project)
    proj, bare = _split(key)
    if repo is None or not bare or (head is not None and not valid_commit_ref(head)):
        return None
    if fetch and head is None:
        try:
            git._maybe_fetch(repo)
        except Exception:
            pass
    ref = head or ref
    prefix = f"({_ere(proj)}:)?" if proj else ""
    pattern = f"^Plan-Item:[ \t]*{prefix}{_ere(bare)}[ \t]*$"
    out = _ok(git, repo, [
        "log", "--date-order", "--no-show-signature", "-E", "--grep", pattern,
        "--regexp-ignore-case", "--grep", REVERT_GREP,
        "--format=%H%x1f%cI%x1f%s%x1f%B%x1d", "--end-of-options", ref])
    if out is None:
        return None
    hits, candidates, reverts, seen = [], {}, {}, 0
    for record in out.split("\x1d"):
        fields = record.strip("\n").split("\x1f")
        if len(fields) != 4 or not valid_commit_ref(fields[0]):
            continue
        sha, date, subject, message = fields
        if (revert := delivery_revert(message)) is not None:
            reverts[sha] = revert
        elif re.search(pattern, message, re.M | re.I):
            seen += 1
            if (limit is None or seen <= _GREP_WINDOW) and (names := {key, bare}.intersection(plan_items(message))):
                candidates[sha] = names
                hits.append({"sha": sha, "date": date, "subject": subject})
    cancelled = _cancelled_delivery(git, repo, candidates, reverts) if candidates else ()
    commits = [c for c in hits if c["sha"] not in cancelled][:limit]
    if limit is not None and not commits and seen >= _GREP_WINDOW:
        return None
    for commit in (commits[:1] if limit is not None else commits):
        merge = _merge_of(git, repo, ref, commit["sha"])
        if merge:
            commit["merge"] = merge
    return commits


def _merge_of(git, repo, ref, sha):
    """The first-parent merge on *ref* that introduced *sha*, or ``None``."""
    own_merge = is_first_parent_merge(git, repo, sha, ref)
    if own_merge is None:
        return None
    if own_merge:
        subject = (_ok(git, repo, ["show", "-s", "--no-show-signature", "--format=%s",
                                   "--end-of-options", sha]) or "").strip()
        return {"sha": sha, "subject": subject, "pr": subject_pr(subject)}
    # Combining --ancestry-path with --first-parent prunes paths through
    # second parents (nested batches and PR branches refreshed from main).
    # Walk ancestry separately, then intersect with the ref's landing merges.
    ancestry = _ok(git, repo, ["rev-list", "--ancestry-path", "--merges",
                              "--end-of-options", f"{sha}..{ref}"])
    if not ancestry:
        return None
    # The whole chain between *sha* and *ref* is listed: containing merges form
    # a prefix of it, so its last member is the introducing merge however far
    # behind *ref* the commit sits. One listing costs the same as the ancestry walk.
    out = _ok(git, repo, ["rev-list", "--first-parent", "--merges",
                          "--end-of-options", f"{sha}..{ref}"])
    if out is None:
        return None
    ancestors = set(ancestry.split())
    found = [commit for commit in out.split() if commit in ancestors]
    if not found or not valid_commit_ref(found[-1]):
        return None
    subject = (_ok(git, repo, ["show", "-s", "--no-show-signature", "--format=%s",
                               "--end-of-options", found[-1]]) or "").strip()
    return {"sha": found[-1], "subject": subject, "pr": subject_pr(subject)}


def _head_introduced_by_merge(git, repo, parents, head):
    """True when *head* entered via *parents[1]* of a two-parent merge, not *parents[0]*."""
    if len(parents) != 2 or not all(valid_commit_ref(p) for p in parents) or not valid_commit_ref(head):
        return False
    if parents[1] == head:
        return True
    p0_code, _ = _git(git, repo, ["merge-base", "--is-ancestor", "--end-of-options", head, parents[0]])
    if p0_code != 1:
        return False
    p1_code, _ = _git(git, repo, ["merge-base", "--is-ancestor", "--end-of-options", head, parents[1]])
    return p1_code == 0


def pr_merge_of(git, project, head, *, fallback_pr=None, default_head=None):
    """``{pr, merge, head}`` when *head* was introduced on the second parent of the
    first-parent merge on the default ref, else ``None`` (also when git cannot answer).

    When the merge subject carries no ``#N``, *fallback_pr* (from the GO row) supplies
    the PR number and *head* may be any commit introduced on the merge's second parent;
    otherwise the subject's ``#N`` is authoritative and *head* must equal the second parent.
    """
    repo, ref = _repo_ref(git, project)
    if (repo is None or not valid_commit_ref(head)
            or (default_head is not None and not valid_commit_ref(default_head))):
        return None
    merge = _merge_of(git, repo, default_head or ref, head)
    if not merge:
        return None
    parents = (_ok(git, repo, ["show", "-s", "--format=%P", "--end-of-options",
                               merge["sha"]]) or "").split()
    if len(parents) != 2 or not all(valid_commit_ref(p) for p in parents):
        return None
    if merge["pr"] is not None:
        if parents[1] != head:
            return None
        return {"pr": merge["pr"], "merge": merge["sha"], "head": head}
    if type(fallback_pr) is not int or fallback_pr <= 0:
        return None
    if not _head_introduced_by_merge(git, repo, parents, head):
        return None
    return {"pr": fallback_pr, "merge": merge["sha"], "head": head}


def named_merge(git, project, revision, *, head=None):
    """Verify a named merge on the default ref. Refuse a PR known to be unmerged.

    Returns ``head`` (the PR head), ``pr`` and ``landed``: the commit that is on the default ref,
    which the deploy scan reads (a squash merge leaves the PR head off the ref).
    """
    repo, ref = _repo_ref(git, project)
    if repo is None or (head is not None and not valid_commit_ref(head)):
        return None
    ref = head or ref
    pr = None
    sha = revision.lower()
    if revision.startswith("#"):
        pr = int(revision[1:])
        origin = _ok(git, repo, ["remote", "get-url", "origin"])
        hosted = _github_repo((origin or "").strip())
        if not hosted:
            return None
        timing.check_io_deadline("pull request view")
        try:
            result = subprocess.run(
                ["gh", "pr", "view", str(pr), "--repo", hosted,
                 "--json", "state,mergeCommit,headRefOid"], cwd=repo, capture_output=True,
                text=True, timeout=timing.io_timeout(20), check=True)
            info = json.loads(result.stdout)
            if info["state"] in ("OPEN", "CLOSED"):
                raise Refused("evidence_unverified",
                              f"merge_repo_pr_not_merged: {project} {revision} ({info['state']})")
            if info["state"] != "MERGED":
                return None
            sha = info["mergeCommit"]["oid"]
            pr_head = info["headRefOid"]
        except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError):
            return None
        if not valid_commit_ref(pr_head):
            return None
    if not valid_commit_ref(sha) or _git(
            git, repo, ["merge-base", "--is-ancestor", "--end-of-options", sha, ref])[0] != 0:
        return None
    if pr is not None:
        return {"head": pr_head, "pr": pr, "landed": sha}
    introduced = _merge_of(git, repo, ref, sha)
    landed = sha
    if introduced:
        on_first_parent = _git(git, repo, ["merge-base", "--is-ancestor",
                                          "--end-of-options", sha, f"{introduced['sha']}^1"])[0]
        if on_first_parent not in (0, 1):
            return None
        if on_first_parent == 1:
            landed = introduced["sha"]
    shown = _ok(git, repo, ["show", "-s", "--format=%P%x1f%s", "--end-of-options", landed])
    if shown is None:
        return None
    parent_text, _, subject = shown.partition("\x1f")
    parents = parent_text.split()
    return {"head": parents[1] if len(parents) == 2 else sha, "pr": subject_pr(subject),
            "landed": landed}


_REFS_LOCK = threading.Lock()
_REFS = {}
_REFS_TTL = 10.0


def _refs(git, repo, fresh=False):
    """``(branch names, remote names, {name: sha}, {ref: sha})`` of *repo*, reused for ``_REFS_TTL`` s.

    The id maps let callers ask git about shas, whose answers are cached, instead of ref names.

    One listing serves every row of a ``ready``.  ``None`` = unknown: git
    failed, or the listing hit ``_REF_COUNT`` and may be incomplete.
    """
    now = time.monotonic()
    with _REFS_LOCK:
        hit = _REFS.get(repo)
        if not fresh and hit is not None and now - hit[0] < _REFS_TTL:
            return hit[1]
    out = _ok(git, repo, ["for-each-ref", f"--count={_REF_COUNT}",
                          "--format=%(refname) %(objectname)", "refs/heads", "refs/remotes"])
    remotes = _ok(git, repo, ["remote"])
    if out is None or remotes is None:
        return None
    lines = [line.split() for line in out.splitlines() if line.strip()]
    names = [line[0] for line in lines]
    if len(names) >= _REF_COUNT:
        return None
    shas = {line[0]: line[1] for line in lines if len(line) > 1 and valid_commit_ref(line[1]) and len(line[1]) >= 40}
    snapshot = (tuple(names), frozenset(remotes.split()), shas, {})
    with _REFS_LOCK:
        _REFS[repo] = (time.monotonic(), snapshot)
    return snapshot


def _github_repo(origin):
    ssh = "git" + "@" + "github.com:"
    try:
        parsed = urlsplit(origin)
    except ValueError:
        return None
    path = origin[len(ssh):] if origin.startswith(ssh) else (
        parsed.path.strip("/") if parsed.hostname == "github.com" else "")
    path = path.removesuffix(".git")
    return path if re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", path) else None


def _closed_lane_pr(git, repo, hosted, branch, head):
    """Return the verified closed PR number, zero for open work, None on error."""
    fields = "number,state,headRefOid,isCrossRepository"
    timing.check_io_deadline("closed lane pull request")
    try:
        result = subprocess.run(
            ["gh", "pr", "list", "--repo", hosted, "--head", branch, "--state", "all",
             "--limit", "100", "--json", fields], cwd=repo, capture_output=True,
            text=True, timeout=timing.io_timeout(20), check=False)
        prs = json.loads(result.stdout) if result.returncode == 0 else None
    except (OSError, ValueError, subprocess.TimeoutExpired):
        return None
    if not isinstance(prs, list) or len(prs) >= 100 or any(
            not isinstance(pr, dict) or type(pr.get("number")) is not int
            or pr["number"] <= 0 or pr.get("state") not in ("OPEN", "CLOSED", "MERGED")
            or not valid_commit_ref(pr.get("headRefOid"))
            or type(pr.get("isCrossRepository")) is not bool for pr in prs):
        return None
    own = [pr for pr in prs if not pr["isCrossRepository"]]
    if any(pr["state"] == "OPEN" for pr in own):
        return 0
    for pr in own:
        if pr["state"] != "CLOSED" or pr["headRefOid"] != head:
            continue
        ref = f"refs/pull/{pr['number']}/head"
        branch_ref = "refs/heads/" + branch
        live = _ok(git, repo, ["ls-remote", "origin", ref, branch_ref])
        if live is None:
            return None
        refs = dict(reversed(line.split()) for line in live.splitlines() if len(line.split()) == 2)
        if refs.get(ref) == head and refs.get(branch_ref, head) == head:
            return pr["number"]
    return 0


def _snapshot_sha(git, repo, ref, resolved):
    """*ref* as a sha, resolved once per refs snapshot (the dict dies with it); ``None`` when unknown."""
    if ref not in resolved:
        out = _ok(git, repo, ["rev-parse", "--verify", "--end-of-options", ref])
        sha = (out or "").strip()
        resolved[ref] = sha if len(sha) >= 40 and valid_commit_ref(sha) else None
    return resolved[ref]


def open_lanes(git, project, key, fresh=False, *, closed=None, cache=None, frozen=False, head=None):
    """Branches whose name carries the item id and that are not on the ref.

    ``None`` when unknown (no repo, git failure).  Local and remote copies of
    one branch count once (by name without the remote).  A PR head is a
    branch, so an open PR shows by its branch name (``lane/<id lower>``).
    """
    repo, ref = _repo_ref(git, project)
    _, bare = _split(key)
    if repo is None or not bare or (head is not None and not valid_commit_ref(head)):
        return None
    snapshot = _refs(git, repo, fresh)
    if snapshot is None:
        return None
    names, remotes, shas, resolved = snapshot
    target = head or _snapshot_sha(git, repo, ref, resolved) or ref
    slug = bare.lower()
    lanes, closed_prs = {}, set()
    verified = {} if cache is None else cache  # hosted-PR answers a caller keeps between calls
    origin = None
    for full in names:
        remote_ref = full.startswith("refs/remotes/")
        name = full.removeprefix("refs/remotes/" if remote_ref else "refs/heads/")
        if slug not in name.lower() or ref in (name, full) or not valid_ref(full):
            continue
        head, _, rest = name.partition("/")
        short = rest if remote_ref and head in remotes and rest else name
        code, _ = _git(git, repo, ["merge-base", "--is-ancestor",
                                   "--end-of-options", shas.get(full, full), target])
        if code == 0:            # already on the ref: finished, not open
            continue
        if code != 1:            # git error: the whole answer is unknown
            return None
        if not remote_ref or head == "origin":
            if origin is None:
                origin = _ok(git, repo, ["remote", "get-url", "origin"]) if "origin" in remotes else ""
                if origin is None:
                    return None
            hosted = _github_repo(origin.strip())
            if hosted:
                tip = shas.get(full) or _ok(git, repo, ["rev-parse", "--verify", "--end-of-options", full])
                if tip is None or not valid_commit_ref(tip.strip()):
                    return None
                identity = (repo, hosted, short, tip.strip())  # a cache is shared between checkouts and their origins
                if identity not in verified:
                    if frozen:        # a warm answer that no longer matches is unknown, never a forge call
                        return None
                    verified[identity] = timing.merge_lookup(("closed_lane_pr", id(git), *identity), lambda:
                                                             _closed_lane_pr(git, *identity))
                pr = verified[identity]
                if pr is None:
                    return None
                if pr:
                    closed_prs.add((short, pr))
                    continue
        lanes.setdefault(short, name)
        if len(lanes) >= _LANE_LIMIT:
            break
    if closed is not None:
        closed.extend({"branch": branch, "pr": pr} for branch, pr in sorted(closed_prs)
                      if branch not in lanes)
    return list(lanes.values())


def decision_texts(decisions, ids):
    """Nonempty DECISION cells for cited ids; state lives only in decision_book.

    Preserve reference spelling and the adapter's first nonempty, whitespace-
    collapsed cell semantics, including retired decisions. Enforcement must
    continue reading the adapter directly, never this best-effort read view.
    Same-size, same-mtime rewrites may leave decision_book stale; enforcement stays fresh.
    """
    try:
        rows = decision_book(decisions)["rows"]
    except Exception:
        rows = {}
    texts = {}
    for did in ids:
        try:
            if decisions is not None and not isinstance(decisions, DecisionsAdapter):
                text = decisions.text(did)
                if text:
                    texts[did] = text
                continue
            canonical = DecisionsAdapter._canonical(did)
        except Exception:
            continue
        for row in rows.get(canonical, ()):
            try:
                text = re.sub(r"\s+", " ", _decision_cell(row)).strip()
            except Exception:
                continue
            if text:
                texts[did] = text
                break
    return texts
