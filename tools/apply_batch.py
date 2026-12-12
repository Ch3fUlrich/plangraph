#!/usr/bin/env python3
"""Apply an ordered ops YAML batch through the keeper HTTP API (X7d). With --queue-line/--queue-file the tool appends the QUEUE line only after an applied N of N batch."""
import argparse
import hashlib
import json
import os
import re
import sys
import urllib.error
import urllib.request
from collections import Counter

import yaml

import apply_batch_atomic as atomic
import apply_batch_transport as transport

# No built-in keeper URL (D-A): --url or PG_URL required; main() reads the env at call time.
TIMEOUT = transport.TIMEOUT
SNAPSHOT_TIMEOUT = 60  # MD-SYNC-SNAPSHOT-TIMEOUT: the keeper "snapshot" GET is large; its own budget.
ATOMIC_SPLIT_SIZE = 100
OP_SPECS = {
    "create": (["item"], {}),
    "edit": (["key", "fields"], {"fields": dict}),
    "legacy_state": (["key", "state"], {}),
    "add_evidence": (["key", "kind"], {}),
    "close_on_decision": (["key"], {}),
    "cancel": (["key"], {}),
    "priority": (["key", "priority"], {"priority": int}),
    "rehome": (["key", "new_project"], {"new_project": str}),
    "set_kind": (["key", "kind"], {"kind": str}),
    "add_dep": (["key", "dep"], {"dep": str}),
    "remove_dep": (["key", "dep"], {"dep": str}),
}
OP_ALLOWED = {
    "create": {"op", "item"},
    "edit": {"op", "key", "fields"},
    "legacy_state": {"op", "key", "state", "note"},
    "add_evidence": {"op", "key", "kind", "ref", "repo"},
    "close_on_decision": {"op", "key"},
    "cancel": {"op", "key", "reason"},
    "priority": {"op", "key", "priority"},
    "rehome": {"op", "key", "new_project", "host"},
    "set_kind": {"op", "key", "kind"},
    "add_dep": {"op", "key", "dep"},
    "remove_dep": {"op", "key", "dep"},
}
TOP_ALLOWED = {"batch", "principal", "source", "source_sha256", "ops", "base_seq"}
PIN_MISMATCH_MARK = "sha256 mismatch"
LEGACY_STATES = ("claimed", "in_review")
# \Z ensures end of string; [^:@/\s] excludes whitespace (including newline)
KEY_RE = re.compile(r"^[^:@/\s]+:[^:@/\s]+\Z")
class BatchError(Exception):
    """A local (pre-flight or per-op) problem: reported as code ``error``."""
class ApiError(Exception):
    """A refusal or transport failure returned by the keeper API."""
    def __init__(self, code, msg):
        super().__init__(f"{code} {msg}")
        self.code = code
        self.msg = msg
def sha256_of(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(65536), b""): digest.update(chunk)
    return digest.hexdigest()
class _DupLoader(yaml.SafeLoader):
    """Safe loader that refuses duplicate mapping keys (nested too)."""
def _dup_mapping(loader, node, deep=False):
    mapping = {}
    for key_node, value_node in node.value:
        key = loader.construct_object(key_node, deep=True)
        try:
            dup = key in mapping
        except TypeError:
            raise BatchError("invalid mapping key") from None
        if dup:
            raise BatchError(f"duplicate key {key!r}")
        mapping[key] = loader.construct_object(value_node, deep=True)
    return mapping
_DupLoader.add_constructor(yaml.resolver.BaseResolver.DEFAULT_MAPPING_TAG, _dup_mapping)
def resolve_source(batch_file, source):
    base = os.path.dirname(os.path.realpath(batch_file))
    if not os.path.isabs(source):
        source = os.path.join(base, source)
    return os.path.realpath(source)
def load_batch(path):
    with open(path, "r", encoding="utf-8") as handle:
        try:
            data = yaml.load(handle, Loader=_DupLoader)
        except yaml.YAMLError as exc:
            raise BatchError(f"batch is not valid YAML: {exc}") from None
    if not isinstance(data, dict):
        raise BatchError("batch must be a YAML mapping")
    for key in data:
        if key not in TOP_ALLOWED:
            raise BatchError(f"unknown top-level key {key!r}")
    for field in ("batch", "principal", "source", "source_sha256"):
        if not data.get(field):
            raise BatchError(f"batch is missing {field!r}")
    ops = data.get("ops")
    if not isinstance(ops, list) or not ops:
        raise BatchError("ops must be a non-empty list")
    if "base_seq" in data:
        base_seq = data["base_seq"]
        if isinstance(base_seq, bool) or not isinstance(base_seq, int) or base_seq < 0:
            raise BatchError("base_seq must be a non-negative integer")
    return data
def op_key(op):
    """Display key: a create lists every item key."""
    if op.get("op") == "create":
        item = op.get("item")
        items = item if isinstance(item, list) else [item]
        keys = [f"{e['project']}:{e['id']}" for e in items
                if isinstance(e, dict) and e.get("project") and e.get("id")]
        return ", ".join(keys) if keys else "-"
    return op.get("key") or "-"
def _check_item(item):
    if not isinstance(item, dict):
        raise BatchError("create item must be a mapping")
    for field in ("project", "id"):
        if not item.get(field):
            raise BatchError(f"create item is missing {field!r}")
        if not isinstance(item[field], str):
            raise BatchError(f"create item {field!r} must be a string")
def validate_op(op):
    if not isinstance(op, dict) or "op" not in op:
        raise BatchError("op must be a mapping with an 'op' field")
    name = op["op"]
    if not isinstance(name, str):
        raise BatchError(f"op field must be a string, got {type(name).__name__}")
    if name not in OP_SPECS:
        raise BatchError(f"unknown op {name!r}")
    unknown = set(op) - OP_ALLOWED[name]
    if unknown:
        raise BatchError(f"{name} has unknown field(s): "
                         f"{', '.join(sorted(map(str, unknown)))}")
    required, types = OP_SPECS[name]
    for field in required:
        if op.get(field) is None:
            raise BatchError(f"{name} is missing {field!r}")
        if field in types and not isinstance(op[field], types[field]):
            raise BatchError(f"{name}: {field!r} must be "
                             f"{types[field].__name__}")
    if name == "create":
        item = op["item"]
        if isinstance(item, list):
            if not item:
                raise BatchError("create item list is empty")
            for entry in item:
                _check_item(entry)
        else:
            _check_item(item)
    for f in ("kind", "note", "reason", "state", "repo", "key", "host", "dep"):
        if f in op and op[f] is not None and not isinstance(op[f], str):
            raise BatchError(f"{name}: {f!r} must be str")
    if op.get("ref") is not None and not isinstance(op.get("ref"), dict):
        raise BatchError("add_evidence: 'ref' must be a mapping")
    if name == "priority" and isinstance(op["priority"], bool):
        raise BatchError("priority: 'priority' must be int")
    if name == "legacy_state" and op["state"] not in LEGACY_STATES:
        raise BatchError(f"legacy_state: state must be one of "
                         f"{', '.join(LEGACY_STATES)}")
    if name == "rehome" and not op["new_project"]:
        raise BatchError("rehome: 'new_project' must be a non-empty string")
    key = op.get("key")
    if key is not None and not KEY_RE.match(str(key)):
        raise BatchError(f"key {key!r} must be 'project:ID'")
    if name == "edit" and isinstance(op.get("fields"), dict) and "depends_on" in op["fields"]:
        deps = op["fields"]["depends_on"]
        if isinstance(deps, dict):
            if not deps or (set(deps) - {"add", "remove"}):
                raise BatchError("edit: depends_on takes only add/remove lists of keys")
            for k, v in deps.items():
                if not isinstance(v, list) or not all(isinstance(x, str) and not isinstance(x, bool) for x in v):
                    raise BatchError("edit: depends_on takes only add/remove lists of keys")
        elif isinstance(deps, list):
            if not all(isinstance(x, str) and not isinstance(x, bool) for x in deps):
                raise BatchError("edit: depends_on takes only add/remove lists of keys")
        else:
            raise BatchError("edit: depends_on takes only add/remove lists of keys")
def _validate_definition_text(op):
    """Run Keeper text checks that need only the submitted definition."""
    # The tool also runs straight from a checkout, outside an installed Keeper.
    source_dir = os.path.abspath(os.path.join(os.path.dirname(os.path.realpath(__file__)),
                                             os.pardir, "src"))
    if sys.path[:1] != [source_dir]:
        sys.path.insert(0, source_dir)
    from plangraph.keeper.errors import Refused
    from plangraph.keeper.store_create import CreateMixin
    from plangraph.keeper.store_input import InputMixin
    from plangraph.keeper.store_tiers import (
        check_named_review_model, check_seat_clause_tier, default_review_tier, validated_review_tier,
    )

    create = op["op"] == "create"
    fields = op["item"] if create else op["fields"]
    try:
        for definition in fields if isinstance(fields, list) else [fields]:
            key = f"{definition['project']}:{definition['id']}" if create else op["key"]
            InputMixin._check_text(definition, key)
            check_named_review_model(definition, key)
            tier = definition.get("review_tier")
            if create:
                CreateMixin._folded_note(definition, key)
                if tier is None:
                    tier = default_review_tier(definition["project"], definition["id"],
                                               definition.get("title"), definition.get("track"))
            else:
                InputMixin._criteria_amendment_fields(definition, key)
            if tier is not None:
                check_seat_clause_tier(definition.get("done_criteria"), validated_review_tier(tier))
    except Refused as exc:
        raise BatchError(str(exc)) from None


def build_request(op, source, digest):
    name = op["op"]
    if name == "create":
        item = op["item"]
        return "create_items", {"items": item if isinstance(item, list)
                                       else [item]}
    if name == "edit":
        return "edit_definition", {"key": op["key"], "fields": op["fields"]}
    if name == "legacy_state":
        return "set_legacy_state", {"key": op["key"], "state": op["state"],
                                    "note": op.get("note", "")}
    if name == "add_evidence":
        ref = dict(op.get("ref") or {})
        if op.get("repo") is not None: ref["repo"] = op["repo"]
        return "add_evidence_router", {"key": op["key"], "kind": op["kind"],
                                       "ref": ref}
    if name == "close_on_decision":
        return "close_on_decision", {"key": op["key"], "batch_ref": f"{source}@{digest}"}
    if name == "cancel":
        return "cancel", {"key": op["key"], "reason": op.get("reason", "")}
    if name == "priority":
        return "set_priority", {"key": op["key"], "n": op["priority"]}
    if name == "set_kind":
        return "set_kind", {"key": op["key"], "kind": op["kind"]}
    if name == "rehome":
        return "rehome", {"key": op["key"], "new_project": op["new_project"],
                          "host": op.get("host")}
    if name in ("add_dep", "remove_dep"):
        # No single-verb route: ``--per-op`` sends the op as its own one-op
        # apply_ops call, so it keeps the atomic verb's checks (and result).
        return "apply_ops", {"ops": [op]}
    raise BatchError(f"unknown op {name!r}")
class Session(transport.Session):
    """Compatibility seam with explicitly injected entry-point exceptions."""
    def __init__(self, url, token):
        super().__init__(url, token, errors=(BatchError, ApiError), parse_error=_parse_error)
def _parse_error(raw, status):
    try:
        data = json.loads(raw.decode("utf-8"))
        return data.get("error", str(status)), data.get("msg", "")
    except (ValueError, AttributeError):
        return str(status), ""
def read_token(path):
    try:
        with open(path, "r", encoding="utf-8") as handle:
            raw = handle.read()
    except UnicodeDecodeError as exc:
        raise BatchError(f"cannot read token file: {exc.__class__.__name__}") from None
    except (OSError, TypeError, ValueError) as exc:
        raise BatchError(f"cannot read token file: {exc}") from None
    token = raw.strip()
    if not token:
        raise BatchError("token file is empty")
    # Refuse any token that is not printable ASCII without whitespace
    if not token.isascii() or not token.isprintable() or any(ch.isspace() for ch in token):
        raise BatchError("token contains invalid characters (must be printable ASCII, no whitespace)")
    return token
def print_help(out):
    out.write("usage: apply_batch.py BATCH.yaml --url URL --token-file PATH "
              "[--dry-run] [--preview] [--from N] [--per-op] [--allow-no-whoami] "
              "[--timeout SECONDS] [--queue-line TEXT --queue-file PATH]\n")
def main(argv=None, out=None, err=None):
    args_in = list(sys.argv[1:] if argv is None else argv)
    out = out or sys.stdout
    err = err or sys.stderr
    parser = argparse.ArgumentParser(add_help=False)
    parser.add_argument("batch_file", nargs="?")
    parser.add_argument("--url", default=None)
    parser.add_argument("--token-file", required=True)
    parser.add_argument("--dry-run", action="store_true")
    parser.add_argument("--preview", action="store_true")
    parser.add_argument("--from", dest="from_n", default=None)
    parser.add_argument("--allow-no-whoami", action="store_true")
    parser.add_argument("--per-op", action="store_true")
    parser.add_argument("--timeout", default=transport.MUTATION_TIMEOUT)
    parser.add_argument("--queue-line", default=None)
    parser.add_argument("--queue-file", default=None)
    try:
        opts = parser.parse_args(args_in)
    except SystemExit:
        print_help(err)
        if any(a.split("=", 1)[0] in ("--queue-line", "--queue-file")
               for a in args_in):
            out.write("error: bad arguments (see usage)\n")
        return 2
    queue_attempt = opts.queue_line is not None or opts.queue_file is not None
    queue_mode = opts.queue_line is not None and opts.queue_file is not None
    _buf = []
    def line(text, refusal=False):
        if queue_mode:
            _buf.append((text, refusal))
        else:
            out.write(text + "\n")
            out.flush()
    def _done(rc):
        if not queue_mode:
            return rc
        seq = list(_buf)
        _buf.clear()
        if rc != 0:
            for i, (_, marked) in enumerate(seq):
                if marked:
                    if i:
                        seq.insert(0, seq.pop(i))
                    break
        for text, _ in seq:
            out.write(text + "\n")
        out.flush()
        return rc
    if (opts.queue_line is None) != (opts.queue_file is None):
        err.write("error: --queue-line and --queue-file must be given together\n")
        line("error: --queue-line and --queue-file must be given together",
             refusal=True)
        print_help(err)
        return _done(2)
    if queue_mode and ("\n" in opts.queue_line or "\r" in opts.queue_line):
        err.write("error: --queue-line must be a single line\n")
        line("error: --queue-line must be a single line", refusal=True)
        return _done(2)
    if opts.preview and not opts.dry_run:
        err.write("error: --preview needs --dry-run\n")
        line("error: --preview needs --dry-run", refusal=True)
        return _done(2)
    if opts.preview and opts.per_op:
        err.write("error: --preview needs the atomic mode (drop --per-op)\n")
        line("error: --preview needs the atomic mode (drop --per-op)", refusal=True)
        return _done(2)
    if not opts.batch_file:
        print_help(err)
        if queue_mode:
            line("error: missing BATCH.yaml argument", refusal=True)
        return _done(2)
    url = opts.url or os.environ.get("PG_URL")
    if not url:
        msg = "error: no keeper URL: pass --url or set PG_URL"
        err.write(msg + "\n")
        if queue_attempt:
            line(msg, refusal=True)
        print_help(err)
        return _done(2)
    start = 1
    if opts.from_n is not None:
        try:
            start = int(opts.from_n)
        except (ValueError, TypeError):
            err.write(f"error: --from must be an integer, "
                      f"got {opts.from_n!r}\n")
            if queue_attempt:
                line(f"error: --from must be an integer, "
                     f"got {opts.from_n!r}", refusal=True)
            return _done(2)
    def fail(n, name, key, code, message):
        if code in ("unknown outcome", "unreachable"):
            for text in transport.uncertain(identity, submitted, message):
                line(text, refusal=True)
            return _done(1)
        line(f"op {n} {name} {key}: {code} {message}", refusal=True)
        line(f"resume with --from {n}")
        return _done(1)
    try:
        try:
            mutation_timeout = transport.timeout_seconds(opts.timeout)
        except ValueError as exc:
            err.write(f"error: {exc}\n")
            line(f"error: {exc}", refusal=True)
            return _done(2)
        data = load_batch(opts.batch_file)
        base_seq = data.get("base_seq")
        if opts.per_op and base_seq is not None:
            err.write("error: base_seq needs the atomic mode (drop --per-op)\n")
            line("error: base_seq needs the atomic mode (drop --per-op)", refusal=True)
            return _done(2)
        ops = data["ops"]
        total = len(ops)
        if start < 1 or start > total:
            err.write(f"error: --from must be between 1 and {total}, "
                      f"got {opts.from_n!r}\n")
            if queue_attempt:
                line(f"error: --from must be between 1 and {total}, "
                     f"got {opts.from_n!r}", refusal=True)
            return _done(2)
        source = resolve_source(opts.batch_file, data["source"])
        try:
            digest = sha256_of(source)
        except OSError as exc:
            raise BatchError(f"cannot read source file: {exc}") from None
        if digest != data["source_sha256"]:
            line(f"source {source}: {PIN_MISMATCH_MARK} "
                 f"(refusing before any call)", refusal=True)
            return _done(1)
        # Read and validate token early so token errors exit 2
        try:
            token = read_token(opts.token_file)
        except BatchError as exc:
            err.write(f"error: {exc}\n")
            if queue_attempt:
                line(f"error: {exc}", refusal=True)
            return _done(2)
        # Pre-validate all ops before any execution (dry-run or live); every refused entry is
        # listed, and one refused entry applies nothing.
        refused = []
        for n, op in enumerate(ops, 1):
            if n < start:
                continue
            name = op.get("op") if isinstance(op, dict) else "?"
            key = op_key(op) if isinstance(op, dict) else "-"
            # Initialize verb before try so except block can't see unbound/stale name
            verb = op.get("op") if isinstance(op, dict) else "?"
            try:
                validate_op(op)
                if opts.dry_run and not opts.preview and name in ("create", "edit"):
                    _validate_definition_text(op)
                # Also ensure the request body is JSON-encodable
                verb, body = build_request(op, source, digest)
                json.dumps(body, allow_nan=False)
                transport.operation_identity(data["principal"], verb, body, digest, f"index {n}")
            except BatchError as exc:
                refused.append((n, name, key, str(exc)))
            except (TypeError, ValueError) as exc:
                refused.append((n, name, key, f"cannot encode {verb}: {exc.__class__.__name__}"))
        if refused:
            for n, name, key, message in refused:
                line(f"op {n} {name} {key}: error {message}", refusal=True)
            line(f"resume with --from {refused[0][0]}")
            line(f"refused {len(refused)} of {total - start + 1} entries; nothing applied")
            return _done(1)
        # Criteria changes depend on the item's current definition, so validate
        # them under the same Keeper transaction as a real apply.
        criteria_preview = opts.dry_run and any(
            op["op"] == "edit" and "done_criteria" in op["fields"] for op in ops[start - 1:])
        preview = opts.preview or criteria_preview
        if preview and opts.per_op:
            line("error: criteria dry runs need the atomic mode (drop --per-op)", refusal=True)
            return _done(2)
        submitted_count = total - start + 1
        if not opts.per_op and submitted_count > ATOMIC_SPLIT_SIZE:
            line(f"warning: {submitted_count} operations may exceed the proxy deadline; "
                 f"use ordered, dependency-closed batches of at most {ATOMIC_SPLIT_SIZE} operations")
        if opts.dry_run and not preview:
            for n, op in enumerate(ops, 1):
                if n < start:
                    continue
                name = op.get("op") if isinstance(op, dict) else "?"
                key = op_key(op) if isinstance(op, dict) else "-"
                line(f"plan {n} {op.get('op')} {key}")
                if (name == "edit" and isinstance(op.get("fields"), dict)
                        and isinstance(op["fields"].get("depends_on"), list)):
                    line(f"note {n} edit {key}: depends_on list REPLACES the whole list (use {{add: [...], remove: [...]}} to keep others)")
            counts = Counter(op.get("op") for op in ops[start - 1:]
                             if isinstance(op, dict))
            line("dry run: " + (", ".join(f"{name} {counts[name]}"
                                          for name in sorted(counts))
                                 or "no ops") + " (no calls made)")
            return _done(0)
        atomic_body = atomic.payload(ops, start, source, digest, base_seq, preview,
                                    name=data["batch"])
        identity = transport.operation_identity(data["principal"], "apply_ops", atomic_body, digest, f"slice {start}-{total}")
        session = Session(url, token)
        session.mutation_timeout = mutation_timeout
    except (BatchError, OSError) as exc:
        err.write(f"error: {exc}\n")
        if queue_mode:
            line(f"error: {exc}", refusal=True)
        return _done(1)
    try:
        who = session.get("whoami")
        who_name, who_role = who.get("name"), who.get("role")
        line(f"acting as {who_name} ({who_role})")
        # A role-l1 token passes only with an apply grant; the keeper still
        # refuses every key outside the granted projects.
        grants = (session.get("apply_grants").get("grants")
                  if who_role == "l1" else None)
        if who_name != data["principal"] or not (
                who_role == "router" or (who_role == "l1" and grants)):
            line(f"error: principal mismatch: batch wants "
                 f"{data['principal']!r} (router or granted l1), token acts as "
                 f"{who_name!r} ({who_role}) (refusing before any call)",
                 refusal=True)
            return _done(1)
        if who_role == "l1" and opts.per_op:
            # --per-op sends single verbs outside the grant gate and the report line.
            line("error: a granted l1 token needs the atomic mode (drop --per-op; "
                 "refusing before any call)", refusal=True)
            return _done(2)
    except ApiError as exc:
        if opts.allow_no_whoami and opts.per_op:
            # --per-op sends single verbs outside the grant gate: it needs the
            # identity (and any apply grant) verified, so a lookup error stops it.
            msg = f" ({exc.msg})" if exc.msg else ""
            line(f"error: identity lookup failed: {exc.code}{msg}; --per-op needs a "
                 "verified router or l1 identity (refusing before any call)", refusal=True)
            return _done(2)
        if opts.allow_no_whoami:
            msg = f" ({exc.msg})" if exc.msg else ""
            err.write(f"warning: whoami failed ({exc.code}){msg}, continuing due to --allow-no-whoami\n")
        else:
            msg = f" ({exc.msg})" if exc.msg else ""
            err.write(f"error: whoami failed: {exc.code}{msg}\n")
            if queue_attempt:
                line(f"error: whoami failed: {exc.code}{msg}", refusal=True)
            return _done(2)
    applied = Counter()
    done = 0
    if not opts.per_op:
        submitted = f"slice {start}-{total}"
        line(f"operation {identity}; {submitted} (reconciliation fingerprint, not an idempotency key)")
        try:
            code, report = atomic.send(session, ops, start, source, digest,
                                       (ApiError, BatchError), op_key,
                                       base_seq=base_seq,
                                       dry_run=preview,
                                       batch_label=data.get("batch"),
                                       identity=identity, submitted=submitted)
        except Exception as exc:
            if not queue_mode:
                raise
            line(f"error: unexpected {exc.__class__.__name__} during apply "
                 f"(batch state unknown)", refusal=True)
            return _done(1)
        # refusal_lines()/send() put the error first, so index 0 is the refusal.
        for i, text in enumerate(report):
            line(text, refusal=bool(code and i == 0))
        if preview and not code:
            line("preview: nothing applied (dry run on the keeper)")
            return _done(code)
        if code:
            return _done(code)
    for n, op in enumerate(ops, 1):
        if n < start:
            continue
        name = op.get("op") if isinstance(op, dict) else "?"
        key = op_key(op) if isinstance(op, dict) else "-"
        try:
            if opts.per_op:
                verb, body = build_request(op, source, digest)
                submitted = f"index {n}"
                identity = transport.operation_identity(data["principal"], verb, body, digest, submitted)
                line(f"operation {identity}; {submitted} (reconciliation fingerprint, not an idempotency key)")
                reply = atomic.parsed(session.post(verb, body, timeout=session.mutation_timeout))
                for text in atomic.warnings(reply): line(text)
                if reply is None or ("applied" in reply and reply["applied"] != 1):
                    raise ApiError("unknown outcome", "unreadable or short keeper reply "
                                            "(op state unknown)")
        except BatchError as exc:
            return fail(n, name, key, "error", str(exc))
        except ApiError as exc:
            return fail(n, name, key, exc.code, exc.msg)
        except Exception as exc:
            if not queue_mode:
                raise
            return fail(n, name, key, "error",
                        f"unexpected {exc.__class__.__name__} (op state unknown)")
        line(f"ok {n} {name} {key}")
        applied[name] += 1
        done += 1
    skipped = start - 1
    counts = ", ".join(f"{name} {applied[name]}" for name in sorted(applied))
    summary = f"summary: {counts} (applied {done} of {total}" if counts \
        else f"summary: no ops (applied {done} of {total}"
    if skipped:
        summary += f", skipped {skipped} (before --from)"
    line(summary + ")")
    if queue_mode:
        if skipped or done != total:
            return _done(0)
        try:
            payload = (opts.queue_line + "\n").encode("utf-8")
        except (OSError, UnicodeError) as exc:
            detail = (getattr(exc, "strerror", None) or str(exc)
                      or exc.__class__.__name__)
            line(f"error: batch applied but queue line not written: {detail}",
                 refusal=True)
            return _done(3)
        try:
            fd = os.open(opts.queue_file,
                         os.O_WRONLY | os.O_APPEND | os.O_CREAT
                         | os.O_NOFOLLOW, 0o600)
            try:
                offset = 0
                while offset < len(payload):
                    n = os.write(fd, payload[offset:])
                    if not n:
                        raise OSError("short write returned 0")
                    offset += n
            finally:
                os.close(fd)
        except (OSError, UnicodeError) as exc:
            detail = (getattr(exc, "strerror", None) or str(exc)
                      or exc.__class__.__name__)
            line(f"error: batch applied but queue line not written: {detail}",
                 refusal=True)
            return _done(3)
        line(f"queue: appended to {opts.queue_file}")
        return _done(0)
    return 0
if __name__ == "__main__":
    sys.exit(main())
