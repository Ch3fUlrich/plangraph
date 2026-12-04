#!/usr/bin/env python3
"""check_file_size.py - the tracked-file size gate (AO-400LOC, D-653/D-3198).

Counts the lines of every TRACKED file (``git ls-files -z``, split on NUL:
plain ``ls-files`` mangles non-ASCII names through ``core.quotePath``) in the
checkout the cwd is in and refuses a file that is too big. Source defaults to
1,000 lines and documentation keeps its 800-line cap and path-specific caps.
With ``--head``, the source limit is read as a literal from the measured Git
tree and bounded by the installed checker's authorized ceiling.

WHAT IS COUNTED
---------------
Everything tracked, minus:

  * ``*.lock``, data ``*.json``, ``*.svg``, ``*.min.*``;
  * anything under ``vendor/``, ``third_party/`` or ``node_modules/``;
  * binary content (a NUL byte in the first 8 KiB): the gate counts text,
    and a line count over an image is not a source-size signal;
  * paths listed in ``.filesize-allow`` - one ``path reason`` per line. The
    reason is mandatory: an exemption is a promise, not a shrug.

THE BASELINE (``.filesize-baseline``)
------------------------------------
``path count`` per line: the line count a file already had when the gate
landed. A listed file may shrink below its count, never grow above it; a new
file gets no amnesty at all. The document itself is a ratchet - it may
shrink, never grow - measured against the baseline at ``origin/main`` (the
base the pre-push gate already requires fetched) or, failing that, HEAD.

``--update-baseline`` only LOWERS counts and prunes entries within the limit: it never raises one and never adds
an entry. With no baseline present it writes the first one from the tree it
sees (the one-time generation); from then on the file only ratchets down.
The baseline-vs-reference check runs on the PROPOSED counts before any
write: a refusal writes nothing, so the flag cannot launder a baseline a
hand-edit grew.

Lines are counted ``splitlines()``-style, so a final line without a trailing
newline still counts - a ``wc -l`` count would drop exactly the file whose
author forgot the newline.

Exit: 0 clean (or updated), 1 violations or malformed config, 2 usage.
"""
import argparse
import ast
import os
import subprocess
import sys

LIMIT = 1000
#: The installed checker authorizes this ceiling regardless of either tree's LIMIT.
MAX_SOURCE_LIMIT = 1000
LEGACY_LIMIT = 800
POLICY_PATH = "tools/check_file_size.py"
#: Reserve room for new spawner notes without exceeding the document cap.
DOC_CAPS = {"docs/SPAWNER.md": 728}
DOC_HEADROOM = 60
BASELINE_NAME = ".filesize-baseline"
ALLOW_NAME = ".filesize-allow"
#: Vendored / generated trees; both vendor spellings are covered.
EXCLUDED_DIRS = frozenset(("vendor", "third_party", "node_modules"))
EXCLUDED_SUFFIXES = (".lock", ".json", ".svg")
EXCLUDED_NAME_PARTS = (".min.",)
#: Where the "may shrink, never grow" ratchet reads its reference from.
REFERENCE_REFS = ("origin/main", "HEAD")
#: CI sets this to the base of the change (origin/main on a PR, the pushed-over
#: sha on a push): it is then the only reference, and the gate fails if it
#: does not resolve or is HEAD itself, the change under test.
REQUIRE_BASE_ENV = "FILESIZE_REQUIRE_BASE"
#: Binary sniff: a NUL byte in this window marks binary content (git's own
#: test). The gate counts lines of text, and a line count over an image or a
#: packed blob is not a source-size signal.
BINARY_SNIFF_BYTES = 8 * 1024


def git(root, *args):
    return subprocess.run(["git", "--no-replace-objects", "-C", str(root), *args],
                          capture_output=True, text=True, errors="replace")


def git_toplevel():
    run = subprocess.run(["git", "rev-parse", "--show-toplevel"],
                         capture_output=True, text=True, errors="replace")
    if run.returncode != 0:
        raise SystemExit("check-file-size: the cwd is not in a git checkout "
                         "(run inside one; the gate measures the toplevel)")
    return os.path.abspath(run.stdout.strip())


def is_excluded(path):
    parts = path.split("/")
    name = parts[-1]
    return (any(part in EXCLUDED_DIRS for part in parts)
            or name.endswith(EXCLUDED_SUFFIXES)
            or any(bit in name for bit in EXCLUDED_NAME_PARTS))


def count_lines(path):
    """The editor's count: splitlines(), not the newline count of wc -l."""
    with open(path, "rb") as handle:
        text = handle.read().decode("utf-8", errors="replace")
    return len(text.splitlines())


def is_binary(path):
    """A NUL byte in the first 8 KiB: binary content the gate does not count."""
    with open(path, "rb") as handle:
        return b"\0" in handle.read(BINARY_SNIFF_BYTES)


def full_path(root, rel):
    return os.path.join(root, *rel.split("/"))


def read_allow(path, text=None):
    """``(allowed, errors)`` - `path reason` per line; a reason is mandatory."""
    allowed, errors = set(), []
    if text is None:
        if not os.path.isfile(path):
            return allowed, errors
        with open(path, encoding="utf-8", errors="replace") as handle:
            text = handle.read()
    for number, raw in enumerate(text.splitlines(), 1):
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        fields = line.split(None, 1)
        if len(fields) < 2 or not fields[1].strip():
            errors.append("%s:%d: an allow entry needs a reason: %s"
                          % (ALLOW_NAME, number, line))
        elif fields[0] in allowed:
            errors.append("%s:%d: duplicate entry %s"
                          % (ALLOW_NAME, number, fields[0]))
        else:
            allowed.add(fields[0])
    return allowed, errors


def parse_baseline(text, origin):
    """``(counts, errors)`` from `path count` lines."""
    counts, errors = {}, []
    for number, raw in enumerate(text.splitlines(), 1):
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        fields = line.split()
        if len(fields) != 2:
            errors.append("%s:%d: want `path count`, got: %s"
                          % (origin, number, line))
            continue
        name, count = fields
        try:
            count = int(count)
        except ValueError:
            errors.append("%s:%d: count is not a number: %s"
                          % (origin, number, count))
            continue
        if name in counts:
            errors.append("%s:%d: duplicate entry %s" % (origin, number, name))
            continue
        counts[name] = count
    return counts, errors


def read_baseline(path):
    if not os.path.isfile(path):
        return {}, []
    with open(path, encoding="utf-8", errors="replace") as handle:
        return parse_baseline(handle.read(), BASELINE_NAME)


def reference_baseline(root, refs=REFERENCE_REFS):
    """``(counts, errors, origin)`` the ratchet compares against.

    ``origin/main`` first - a lane is not allowed to grow the baseline relative
    to the base it will merge into - and HEAD when no fetched base carries one
    (a fresh checkout, the first commit of this very file). No reference at
    all means nothing to ratchet against; the per-file limits still hold.
    """
    for ref in refs:
        run = git(root, "show", "%s:%s" % (ref, BASELINE_NAME))
        if run.returncode == 0:
            counts, errors = parse_baseline(run.stdout,
                                            "%s:%s" % (ref, BASELINE_NAME))
            return counts, errors, ref
    return None, [], None


def tree_config(root, tree, path, *, regular=False):
    entry = git(root, "ls-tree", tree, "--", path)
    if entry.returncode:
        raise SystemExit(f"check-file-size: {tree}:{path}: cannot read tree config")
    if not entry.stdout:
        return None
    if regular and not entry.stdout.startswith(("100644 blob ", "100755 blob ")):
        raise SystemExit(f"check-file-size: {tree}:{path}: expected a regular file")
    blob = git(root, "cat-file", "blob", f"{tree}:{path}")
    if blob.returncode:
        raise SystemExit(f"check-file-size: {tree}:{path}: cannot read config blob")
    return blob.stdout


def tree_source_limit(root, tree):
    """Read the pushed LIMIT declaration as data and enforce the trusted ceiling."""
    text = tree_config(root, tree, POLICY_PATH, regular=True)
    if text is None:
        return LEGACY_LIMIT
    error = (f"check-file-size: {tree}:{POLICY_PATH}: invalid source limit; "
             f"expected one literal LIMIT from 1 to {MAX_SOURCE_LIMIT}")
    try:
        module = ast.parse(text)
    except (SyntaxError, RecursionError):
        raise SystemExit(error) from None
    bindings = [node for node in ast.walk(module)
                if isinstance(node, ast.Name) and node.id == "LIMIT"
                and isinstance(node.ctx, (ast.Store, ast.Del))]
    if len(bindings) == 1:
        for statement in module.body:
            if isinstance(statement, ast.Assign) and statement.targets == bindings:
                value = statement.value
                if (isinstance(value, ast.Constant) and type(value.value) is int
                        and 1 <= value.value <= MAX_SOURCE_LIMIT):
                    return value.value
    raise SystemExit(error)


def measure(root, allowed, head=None):
    """``({path: lines}, binaries)`` for every tracked file the gate counts.

    ``-z`` and a NUL split: a name may hold any byte, and plain ``ls-files``
    mangles non-ASCII ones through ``core.quotePath`` into strings that name
    no file at all - such a file would silently never be measured.
    """
    if head:
        command = ["git", "--no-replace-objects", "-C", str(root)]
        tree = subprocess.run([*command, "ls-tree", "-rz", head],
                              capture_output=True, check=True).stdout
        entries = []
        for entry in filter(None, tree.split(b"\0")):
            meta, raw_path = entry.split(b"\t", 1)
            _, kind, oid = meta.split()
            rel = os.fsdecode(raw_path)
            if kind == b"blob" and not is_excluded(rel) and rel not in allowed:
                entries.append((rel, oid))
        result = subprocess.run([*command, "cat-file", "--batch"],
                                input=b"".join(oid + b"\n" for _, oid in entries),
                                capture_output=True, check=True).stdout
        measured, binaries, offset = {}, 0, 0
        for rel, _ in entries:
            try:
                end = result.index(b"\n", offset)
                oid, kind, raw_size = result[offset:end].split()
                size = int(raw_size)
                if kind != b"blob" or size < 0:
                    raise ValueError
            except ValueError:
                raise SystemExit("check-file-size: malformed git cat-file --batch header") from None
            data = result[end + 1:end + 1 + size]
            offset = end + size + 2
            if b"\0" in data[:BINARY_SNIFF_BYTES]:
                binaries += 1
            else:
                measured[rel] = len(data.decode("utf-8", "replace").splitlines())
        return measured, binaries
    run = git(root, "ls-files", "-z")
    if run.returncode != 0:
        raise SystemExit("check-file-size: git ls-files failed: %s"
                         % run.stderr.strip())
    measured, binaries = {}, 0
    for rel in run.stdout.split("\0"):
        if not rel or is_excluded(rel) or rel in allowed:
            continue
        full = full_path(root, rel)
        if not os.path.isfile(full):
            continue
        if is_binary(full):
            binaries += 1
            continue
        measured[rel] = count_lines(full)
    return measured, binaries


def default_limit(path, source_limit):
    if path.startswith("docs/") or path.lower().endswith((".md", ".markdown", ".rst", ".adoc")):
        return LEGACY_LIMIT
    return source_limit


def limit_violations(measured, counts, source_limit, *, doc_headroom=0):
    """The refusal lines for files over their cap (the limit, or their entry)."""
    problems = []
    for path in sorted(measured):
        lines = measured[path]
        limit = default_limit(path, source_limit)
        if lines <= max(limit, counts.get(path, 0)):
            continue
        if path in counts:
            problems.append(
                "FAIL %s: %d lines > baseline %d - a baselined file may "
                "shrink, never grow (split it, or lower the entry with "
                "--update-baseline after splitting)" % (path, lines, counts[path]))
        else:
            problems.append(
                "FAIL %s: %d lines > %d - split it by responsibility, or add "
                "a reasoned %s entry" % (path, lines, limit, ALLOW_NAME))
    for path, cap in sorted(DOC_CAPS.items()):
        cap -= doc_headroom
        if measured.get(path, 0) > cap:
            problems.append(
                "FAIL %s: %d lines > doc cap %d - move a self-contained section "
                "into docs/operations/ and link it (main keeps %d lines of headroom)"
                % (path, measured[path], cap, DOC_HEADROOM))
    return problems


def ratchet_violations(counts, ref_counts, ref_origin):
    """The refusal lines for a baseline document that grew: no entry added,
    none raised, wherever the reference can be read."""
    problems = []
    if ref_counts is None:
        return problems
    for path in sorted(counts):
        if path not in ref_counts:
            problems.append(
                "FAIL %s: entry %s added - %s has no such entry; the "
                "baseline may shrink, never grow"
                % (BASELINE_NAME, path, ref_origin))
        elif counts[path] > ref_counts[path]:
            problems.append(
                "FAIL %s: entry %s raised %d -> %d - the baseline may "
                "shrink, never grow; --update-baseline only lowers counts"
                % (BASELINE_NAME, path, ref_counts[path], counts[path]))
    return problems


def proposed_baseline(counts, measured, exists):
    """``(counts, lowered, created)`` - what ``--update-baseline`` would write.

    Computed before anything is written so the caller can run the ratchet on
    the proposal first: a baseline written before the check is a baseline
    that has already grown by the time the refusal arrives.
    """
    if not exists:
        return ({name: lines for name, lines in measured.items()
                 if lines > default_limit(name, LIMIT)}, 0, True)
    lowered = 0
    for name in list(counts):
        limit = default_limit(name, LIMIT)
        if counts[name] <= limit or measured.get(name, limit + 1) <= limit:
            del counts[name]
            lowered += 1
        elif name in measured and measured[name] < counts[name]:
            counts[name] = measured[name]
            lowered += 1
    return counts, lowered, False


def write_baseline(root, counts):
    with open(full_path(root, BASELINE_NAME), "w", encoding="utf-8",
              newline="\n") as handle:
        for name in sorted(counts):
            handle.write("%s %d\n" % (name, counts[name]))


def main(argv=None):
    ap = argparse.ArgumentParser(
        prog="check-file-size",
        description="refuse a tracked file over its line cap unless the baseline "
                    "grandfathers it (and then only while it keeps shrinking)")
    ap.add_argument("--update-baseline", action="store_true",
                    help="rewrite %s: create it if missing, otherwise only "
                         "lower counts - never raise, never add"
                          % BASELINE_NAME)
    ap.add_argument("--head", help="measure this revision instead of the checkout")
    ap.add_argument("--doc-headroom", action="store_true",
                    help="enforce the headroom reserved by the prompt checks")
    args = ap.parse_args(argv)
    doc_headroom = DOC_HEADROOM if args.doc_headroom else 0

    if args.head and args.update_baseline:
        ap.error("--head cannot be combined with --update-baseline")
    root = git_toplevel()
    target, tree, source_limit = "HEAD", None, LIMIT
    if args.head:
        # Resolve the ref once, then use immutable objects for all reads.
        revision = git(root, "rev-parse", "--verify", "--end-of-options", args.head)
        if revision.returncode:
            ap.error("--head does not resolve to a tree")
        target = revision.stdout.strip()
        resolved = git(root, "rev-parse", "--verify", target + "^{tree}")
        if resolved.returncode:
            ap.error("--head does not resolve to a tree")
        tree = resolved.stdout.strip()
        source_limit = tree_source_limit(root, tree)
        allowed, allow_errors = read_allow(None, text=tree_config(root, tree, ALLOW_NAME) or "")
        counts, base_errors = parse_baseline(tree_config(root, tree, BASELINE_NAME) or "", BASELINE_NAME)
    else:
        allowed, allow_errors = read_allow(full_path(root, ALLOW_NAME))
        counts, base_errors = read_baseline(full_path(root, BASELINE_NAME))
    measured, binaries = measure(root, allowed, tree)
    required = os.environ.get(REQUIRE_BASE_ENV, "")
    if required:
        base = git(root, "rev-parse", "--verify", "--quiet",
                   required + "^{commit}")
        if base.returncode != 0:
            print("check-file-size: %s=%s does not resolve - fetch the base "
                  "(actions/checkout fetch-depth: 0) so the baseline ratchets "
                  "against it, not against HEAD" % (REQUIRE_BASE_ENV, required))
            return 1
        if base.stdout.strip() == git(root, "rev-parse", target).stdout.strip():
            print("check-file-size: %s=%s is HEAD itself - the ratchet would "
                  "compare the change with itself" % (REQUIRE_BASE_ENV, required))
            return 1
    ref_counts, ref_errors, ref_origin = reference_baseline(
        root, (base.stdout.strip(),) if required else ("origin/main", tree or "HEAD"))
    if required and ref_origin is None and counts:
        print("check-file-size: %s=%s carries no %s - nothing to ratchet "
              "the checked-in one against" % (REQUIRE_BASE_ENV, required,
                                               BASELINE_NAME))
        return 1
    if args.update_baseline:
        counts, lowered, created = proposed_baseline(
            counts, measured, os.path.exists(full_path(root, BASELINE_NAME)))
        # The baseline-vs-reference check runs on the PROPOSED counts BEFORE
        # any write: --update-baseline lowers counts, it must never launder
        # an entry a hand-edit added or raised. A refusal writes nothing.
        problems = ratchet_violations(counts, ref_counts, ref_origin)
        problems += limit_violations(measured, counts, source_limit, doc_headroom=doc_headroom)
    else:
        problems = limit_violations(measured, counts, source_limit, doc_headroom=doc_headroom)
        problems += ratchet_violations(counts, ref_counts, ref_origin)
    errors = allow_errors + base_errors + ref_errors
    for line in problems + errors:
        print(line)
    if problems or errors:
        if args.update_baseline:
            print("check-file-size: %s left unchanged" % BASELINE_NAME)
        print("check-file-size: %d violation(s), %d config error(s) - "
              "%d tracked file(s) measured, %d binary file(s) skipped, "
              "%d baseline entr(y/ies)"
              % (len(problems), len(errors), len(measured), binaries,
                 len(counts)))
        return 1
    if args.update_baseline:
        write_baseline(root, counts)
        if created:
            print("check-file-size: wrote %s - %d entr(y/ies) over their caps"
                  % (BASELINE_NAME, len(counts)))
        else:
            print("check-file-size: lowered %d count(s); %d entr(y/ies) kept"
                  % (lowered, len(counts)))
    print("check-file-size: ok - %d tracked file(s) measured, %d binary "
          "file(s) skipped, %d baseline entr(y/ies)"
          % (len(measured), binaries, len(counts)))
    return 0


if __name__ == "__main__":
    sys.exit(main())
