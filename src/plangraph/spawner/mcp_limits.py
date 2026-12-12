"""Compact MCP views, a transport-safe reply size guard and the source-change guard."""
import ast
from collections.abc import Mapping
import hashlib
import importlib
import importlib.machinery
import importlib.util
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import time
import uuid

from plangraph.routing_errors import ParameterRefused, SpawnRefused

MAX_REPLY_BYTES = 8 * 1024 * 1024
PS_ENDED_LIMIT = 20
PS_FIELDS = (
    'run_id', 'status', 'role', 'host', 'pid', 'started', 'ended',
    'last_activity_ts', 'exit_code', 'item_key', 'item_keys', 'parent_session',
    'served_model', 'cwd',
)
RECEIPT_TOOLS = frozenset('plangraph_agent_' + verb for verb in ('spawn', 'status', 'result', 'cancel'))


def run_receipt(record, state):
    """Keep the run evidence and command pointers while leaving the full record on disk."""
    if not isinstance(record, dict):
        return record
    from .notify import spawn_command
    chosen = record.get('chosen_leg') or {}
    planned = (record.get('plan') or {}).get('first_leg') or {}
    completion = record.get('completion') or {}
    placement = record.get('placement') or {}
    run_id = record.get('run_id')
    fields = dict(run_id=run_id, job_id=record.get('job_id'), status=record.get('status'),
                  host=record.get('host'), leg=chosen.get('id') or completion.get('leg') or planned.get('id'),
                  reason=record.get('reason') or record.get('error') or placement.get('reason'),
                  head_sha=record.get('final_head') or completion.get('head_sha') or record.get('head_sha')
                  or (record.get('run_worktree') or {}).get('base_sha') or record.get('base_sha'),
                  fetch_cmd=record.get('fetch_cmd'), seat_group=record.get('seat_group'))
    receipt = {key: value[:2048] for key, value in fields.items() if isinstance(value, str) and value}
    if isinstance(run_id, str) and re.fullmatch(r'run-[A-Za-z0-9]+', run_id):
        receipt.update(wait_cmd=spawn_command('--state', str(state), 'wait', run_id),
                       record_path=str(Path(state) / 'runs' / run_id / 'record.json'))
    if isinstance(record.get('jobs'), list):
        receipt['jobs'] = [run_receipt(job, state) for job in record['jobs']]
    children = record.get('seats') or record.get('writers')
    if isinstance(children, list):
        receipt['run_ids'] = [child['run_id'] for child in children
                              if isinstance(child, dict) and isinstance(child.get('run_id'), str)]
    return receipt


def ps_reply(runs):
    """Keep all live runs and the newest ended runs, without record payloads."""
    live = [run for run in runs if run.get('status') in ('running', 'queued', 'unknown')]
    ended = [run for run in runs if run.get('status') not in ('running', 'queued', 'unknown')]
    selected = live + ended[:PS_ENDED_LIMIT]
    compact = []
    for run in selected:
        row = {key: run[key] for key in PS_FIELDS if key in run}
        if run.get('status') == 'unknown':
            from .remote_ps import safe_diagnostic
            reason = run.get('reason')
            row['reason'] = reason if reason in ('host src missing', 'host unreachable') else 'host query failed'
            if 'error' in run:
                row['error'] = safe_diagnostic(run['error'])
        leg = run.get('chosen_leg')
        if isinstance(leg, dict) and 'id' in leg:
            row['leg'] = leg['id']
        compact.append(row)
    return {'runs': compact, 'total': len(runs), 'omitted': len(runs) - len(compact)}


def encode_reply(reply):
    """Encode one message, replacing oversized payloads with an RPC error."""
    encoded = json.dumps(reply)
    size = len(encoded.encode('utf-8'))
    if size > MAX_REPLY_BYTES:
        return json.dumps({'jsonrpc': '2.0', 'id': reply.get('id'), 'error': {
            'code': -32000,
            'message': f'ReplyTooLarge: reply size {size} bytes exceeds cap {MAX_REPLY_BYTES} bytes',
            'data': {'type': 'ReplyTooLarge', 'exit_code': 1}}})
    return encoded


def _fingerprint(root):
    """Cheap (path, size, mtime_ns) digest of package source and assets.

    Any read failure yields a fresh token, so the identity differs on every call
    and real runs are refused (fail closed) instead of ignoring the file."""
    digest = hashlib.sha256()
    try:
        if not root.is_dir():
            raise OSError('package tree is unavailable')
        for path in sorted(root.rglob('*')):
            if any(part in ('.git', '__pycache__') for part in path.relative_to(root).parts) or path.suffix in ('.pyc', '.pyo'):
                continue
            if path.is_dir():
                continue
            info = path.stat()
            digest.update(f'{path.relative_to(root).as_posix()}\0{info.st_size}\0{info.st_mtime_ns}\0'.encode())
    except OSError:
        digest.update(uuid.uuid4().bytes)
    return digest.hexdigest()


def checkout_head(source=None):
    """Git HEAD of the checkout holding the ``plangraph`` tree ('' when unavailable); ignores cwd and GIT_*."""
    source = Path(source) if source is not None else Path(__file__).resolve().parents[1]
    env = {key: value for key, value in os.environ.items() if not key.startswith('GIT_')}
    try:
        out = subprocess.run(['git', '-C', str(source), 'rev-parse', '--verify', 'HEAD'],
                             env=env, capture_output=True, text=True, encoding='utf-8',
                             errors='replace', check=True, timeout=2).stdout.strip()
        if re.fullmatch(r'(?:[0-9a-f]{40}|[0-9a-f]{64})', out):
            return out
    except (OSError, subprocess.SubprocessError):
        pass
    return ''


def current_source_identity(source=None):
    """Identify the ``plangraph`` package tree real runs import: Git HEAD (when
    available, ignoring cwd and inherited GIT_*) combined with a file fingerprint."""
    source = Path(source) if source is not None else Path(__file__).resolve().parents[1]
    return hashlib.sha256((checkout_head(source) + _fingerprint(source)).encode()).hexdigest()[:12]


def _spawn_modules(root=None, entries=('plangraph.spawner.mcp',), sources=None):
    """Follow package imports at every nesting depth before capturing identity.

    Include transitive imports and package initializers, including imports inside
    functions and platform branches. Resolve only local source modules: imported
    attributes and external dependencies are left to Python's normal importer.
    Read/parse failures abort startup rather than silently weakening the guard.
    """
    root = root or Path(__file__).resolve().parents[1]
    pending, found = list(entries), set()
    while pending:
        name = pending.pop()
        if name in found or not (name == 'plangraph' or name.startswith('plangraph.')):
            continue
        path = root.joinpath(*name.split('.')[1:])
        source = path / '__init__.py' if path.is_dir() else path.with_suffix('.py')
        if not source.is_file():
            continue  # An imported attribute, not a source module.
        found.add(name)
        package = name if source.name == '__init__.py' else name.rpartition('.')[0]
        if name != 'plangraph':
            pending.append(name.rpartition('.')[0])
        text = source.read_text(encoding='utf-8')
        if sources is not None:
            sources[name] = (source, text)
        for node in ast.walk(ast.parse(text, filename=str(source))):
            if isinstance(node, ast.Import):
                pending.extend(alias.name for alias in node.names)
            elif isinstance(node, ast.ImportFrom):
                base = importlib.util.resolve_name('.' * node.level + (node.module or ''), package)
                pending.append(base)
                pending.extend(base + '.' + alias.name for alias in node.names if alias.name != '*')
    return tuple(sorted(found))


_SPAWN_SOURCES = {}
SPAWN_MODULES = _spawn_modules(sources=_SPAWN_SOURCES)


class _FrozenLoader(importlib.machinery.SourceFileLoader):
    def get_code(self, fullname):
        path, text = _SPAWN_SOURCES[fullname]
        return compile(text, str(path), 'exec', dont_inherit=True)


class _FrozenSpawnImports:
    """Keep lazy execution/platform checks while pinning source at MCP import.

    Eager execution of the whole closure would import optional POSIX keeper code
    on Windows. A source snapshot instead prevents both disk and .pyc reloads
    after a checkout update without executing otherwise unused modules.
    """
    def find_spec(self, fullname, path=None, target=None):
        if fullname in _SPAWN_SOURCES:
            source, _ = _SPAWN_SOURCES[fullname]
            return importlib.util.spec_from_file_location(
                fullname, source, loader=_FrozenLoader(fullname, str(source)))


sys.meta_path.insert(0, _FrozenSpawnImports())


#: Modules a reload keeps: the packages, this server and the shared error classes (identity of caught exceptions).
RELOAD_KEEP = frozenset(('plangraph', 'plangraph.spawner', 'plangraph.spawner.mcp',
                         'plangraph.spawner.mcp_limits', 'plangraph.routing_errors'))


def _rebind(namespace, purged):
    """Point every name in ``namespace`` that was bound to a purged module (or one of its top-level
    classes and functions) at the freshly imported one."""
    for key, value in list(namespace.items()):
        if isinstance(value, type(sys)) and value.__name__ in purged:
            namespace[key] = importlib.import_module(value.__name__)
        elif getattr(value, '__module__', None) in purged and getattr(value, '__qualname__', None) == getattr(value, '__name__', 0):
            fresh = getattr(importlib.import_module(value.__module__), value.__name__, None)
            if fresh is not None:
                namespace[key] = fresh


def reload_spawn_sources(namespace, root=None, commit=None):
    """Re-read the spawn import closure from disk and import it fresh, without a process restart.

    Sources are read and parsed before any module is dropped. ``commit`` runs after the fresh import
    and rebinding, still inside the transaction: if it or the import fails, the previous modules,
    package bindings and snapshot are restored and the error propagates. Returns the reloaded names."""
    global SPAWN_MODULES
    fresh = {}
    modules = _spawn_modules(root=root, sources=fresh)
    purged = {name for name in set(modules) | set(SPAWN_MODULES) if name not in RELOAD_KEEP}
    saved_modules = {name: sys.modules[name] for name in purged if name in sys.modules}
    # A package keeps an attribute per imported submodule: rollback must put those back too.
    missing = object()
    saved_bindings = {name: getattr(sys.modules.get(name.rpartition('.')[0]), name.rpartition('.')[2], missing)
                      for name in purged if '.' in name}
    saved_sources, saved_names, saved_namespace = dict(_SPAWN_SOURCES), SPAWN_MODULES, dict(namespace)
    _SPAWN_SOURCES.clear()
    _SPAWN_SOURCES.update(fresh)
    SPAWN_MODULES = modules
    try:
        for name in saved_modules:
            del sys.modules[name]
        for name in purged:  # `from package import module` consults the package attribute before sys.modules
            parent = sys.modules.get(name.rpartition('.')[0])
            if parent is not None and '.' in name:
                parent.__dict__.pop(name.rpartition('.')[2], None)
        for name in sorted(purged):
            if name in _SPAWN_SOURCES and name in saved_modules:
                importlib.import_module(name)
        _rebind(namespace, purged)
        if commit is not None:
            commit()
    except BaseException:
        for name in purged:
            sys.modules.pop(name, None)
        sys.modules.update(saved_modules)
        for name, bound in saved_bindings.items():
            parent = sys.modules.get(name.rpartition('.')[0])
            if parent is None:
                continue
            if bound is missing:
                parent.__dict__.pop(name.rpartition('.')[2], None)
            else:
                setattr(parent, name.rpartition('.')[2], bound)
        _SPAWN_SOURCES.clear()
        _SPAWN_SOURCES.update(saved_sources)
        SPAWN_MODULES = saved_names
        namespace.update(saved_namespace)
        raise
    return tuple(sorted(purged))


SERVED_DIR = 'mcp-sessions'


def publish_served(state, served_sha, identity, error=None):
    """Record the code this MCP process serves, one file per process, for the per-session deploy report."""
    directory = Path(state) / SERVED_DIR
    from plangraph.mcp_supervise.procutil import process_start_time
    row = {'pid': os.getpid(), 'start': process_start_time(os.getpid()), 'served_sha': served_sha,
           'identity': identity, 'route_reload_error': error, 'updated': time.time()}
    try:
        directory.mkdir(parents=True, exist_ok=True)
        tmp = directory / f'.{os.getpid()}.tmp'
        tmp.write_text(json.dumps(row), encoding='utf-8')
        os.replace(tmp, directory / f'{os.getpid()}.json')
    except OSError:
        pass


_VALUE_OPTIONS = ('-W', '-X', '--check-hash-based-pycs')


def _is_mcp_server(argv):
    """True for `<python> [interpreter options] -m plangraph.spawner.mcp` with nothing after the module.

    Python's own parsing rules: `-c CODE`, `-` (script on stdin) and a script path end the interpreter options, so a later
    `-m plangraph.spawner.mcp` is an argument of that program, not the module being run."""
    if not argv or not re.fullmatch(r'python[\d.]*(?:\.exe)?', re.split(r'[\\/]', argv[0])[-1], re.I):
        return False
    i = 1
    while i < len(argv):
        option = argv[i]
        if option == '-m':
            return argv[i + 1:] == ['plangraph.spawner.mcp']
        if option in ('-c', '-') or not option.startswith('-'):   # code, stdin script or script path
            return False
        i += 2 if option in _VALUE_OPTIONS else 1
    return False


def _split_command(text, windows):
    """Command-line tokens; on Windows a double-quoted path with spaces is one token."""
    if windows:
        return [quoted or bare for quoted, bare in re.findall(r'"([^"]*)"|(\S+)', text)]
    return text.split()


def running_mcp_pids(platform=None):
    """pids of live ``python -m plangraph.spawner.mcp`` servers, registered or not; None when unavailable."""
    platform = platform or sys.platform
    try:
        if platform == 'win32':
            out = subprocess.run(['powershell', '-NoProfile', '-Command',
                                  '[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false); '
                                  'Get-CimInstance Win32_Process | ForEach-Object { "$($_.ProcessId) $($_.CommandLine)" }'],
                                 capture_output=True, text=True, encoding='utf-8', errors='replace',
                                 timeout=20, check=True).stdout
        else:
            out = subprocess.run(['ps', '-eo', 'pid=,args='], capture_output=True, text=True,
                                 encoding='utf-8', errors='replace', timeout=20, check=True).stdout
    except (OSError, subprocess.SubprocessError):
        return None
    pids = set()
    for line in out.splitlines():
        pid, _, args = line.strip().partition(' ')
        if pid.isdigit() and _is_mcp_server(_split_command(args, platform == 'win32')):
            pids.add(int(pid))
    return pids - {os.getpid()}


def served_report(state, checkout=None, running=None):
    """Every live MCP server with the sha it serves and whether that is the checkout head.

    Registered rows come from the per-process files (a file is removed only when its process is dead or its pid was
    reused; a live server that started after the census stays listed; liveness never signals). Servers found running but unregistered (started before the code that registers)
    are listed with ``served_sha`` None and ``current`` False: their code cannot be verified.
    ``running`` defaults to the process inventory; None means the inventory is unavailable."""
    from plangraph.mcp_supervise.procutil import pid_matches
    checkout = checkout_head() if checkout is None else checkout
    running = running_mcp_pids() if running is None else running
    rows, seen = [], set()
    for path in sorted((Path(state) / SERVED_DIR).glob('*.json')):
        try:
            row = json.loads(path.read_text(encoding='utf-8'))
            # Bound to the process start time: a reused pid is another process, not this session.
            alive = pid_matches(row['pid'], row.get('start'))
        except (OSError, ValueError, KeyError, TypeError):
            continue
        if not alive:
            path.unlink(missing_ok=True)
            continue
        seen.add(row['pid'])
        rows.append({**row, 'registered': True, 'checkout_sha': checkout,
                     'current': bool(checkout) and row.get('served_sha') == checkout})
    for pid in sorted((running or set()) - seen):
        rows.append({'pid': pid, 'served_sha': None, 'registered': False, 'route_reload_error': None,
                     'checkout_sha': checkout, 'current': False})
    return rows


GUARDED_TOOLS = ('plangraph_agent_spawn', 'plangraph_agent_probe',
                 'plangraph_session_launch', 'plangraph_session_relaunch')


class SourceChanged(SpawnRefused):
    """The MCP process must reconnect before launching from a changed source tree."""


class SourceGuard:
    def __init__(self, identity=None):
        self.identity = identity or current_source_identity
        self.started = self.identity()

    def restart_required(self):
        current = self.identity()
        if current != self.started:
            return f'restart required: {self.started[:12]} -> {current[:12]}, run /mcp reconnect'
        return None

    def check(self, name, arguments):
        """Require a current source tree for tools that start a run, session or probe."""
        dry = (name in ('plangraph_agent_spawn', 'plangraph_session_launch')
               and isinstance(arguments, Mapping) and arguments.get('dry_run') is True)
        if name in GUARDED_TOOLS and not dry:
            if message := self.restart_required():
                raise SourceChanged(message)
            if not isinstance(arguments, Mapping):
                raise ParameterRefused('arguments must be an object')
