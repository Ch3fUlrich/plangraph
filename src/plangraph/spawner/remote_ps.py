"""Optional, bounded SSH fan-out for ps; transport diagnostics stay private."""
from concurrent.futures import ThreadPoolExecutor, wait
import json
import math
import os
from pathlib import Path
import re
import subprocess
import selectors
import threading
import secrets
import shlex
import time
from .item_key import MAX_BATCH_KEYS, valid_item
from .runner import is_terminal

MAX_OUTPUT = 1024 * 1024
MAX_WORKERS = 16

TIMEOUT = 3
# A WSL guest or Windows host answers through wsl.exe or cmd.exe, which starts slower.
SLOW_HOST_FACTOR = 3
FIELDS = ('run_id', 'host', 'status', 'role', 'started', 'ended', 'pid', 'exit_code',
          'item_key', 'item_keys', 'run_kind')
FIELD_TYPES = dict(run_id=(str,), host=(str,), status=(str,), role=(str,),
                   started=(int, float), ended=(int, float, type(None)),
                   pid=(int, type(None)), exit_code=(int, type(None)), item_key=(str, type(None)),
                   item_keys=(list,), run_kind=(str, type(None)))


class HostQueryError(ValueError):
    """Transport failure with a public SSH exit code; stderr stays private."""

    def __init__(self, reason, *, code=None, stderr=''):
        super().__init__(reason)
        self.code, self.stderr = code, stderr


def safe_diagnostic(text):
    """Only structured transport metadata is public; stderr stays private."""
    if isinstance(text, str) and re.fullmatch(
            r'(?:HostQueryError \(SSH exit (?:[0-9]{1,3})\)|'
            r'HostQueryError|TimeoutError|TimeoutExpired|FileNotFoundError|'
            r'PermissionError|OSError|ValueError)', text):
        return text
    return 'host query failed'


def safe_reason(exc):
    """Keep the fixed reason contract, regardless of exception text."""
    if isinstance(exc, HostQueryError):
        return exit_reason(exc.code) or 'host query failed'
    return 'host query failed'


SRC_MISSING = 44
STATE_ENV = 'PLANGRAPH_SPAWN_STATE'


def state_dir_ok(host):
    """The optional spawner state directory of a host, as the registry accepts it.

    Absolute for the host's own kind (a POSIX path, or a Windows drive or UNC path); an empty
    value means none. Characters that cannot be passed on safely are refused: control characters,
    and for cmd.exe the quote and percent sign.
    """
    state = host.get('state_dir')
    if state is None or state == '':
        return True
    if not isinstance(state, str) or re.search(r'[\x00-\x1f\x7f]', state):
        return False
    if 'win_src' not in host:
        return state.startswith('/')
    if re.search(r'["%]', state):
        return False
    unc = re.fullmatch(r'(?:\\\\|//)[^\\/]+[\\/][^\\/]+.*', state)
    return unc is not None or re.match(r'[A-Za-z]:[/\\]', state) is not None


def state_env(host):
    """Environment that points a remote spawner command at the host's state directory."""
    return {STATE_ENV: host['state_dir']} if host.get('state_dir') else {}


def source_check(host):
    if 'win_src' in host:
        src = host['win_src']
        if not isinstance(src, str) or not re.fullmatch(r'[A-Za-z]:[/\\][A-Za-z0-9_ ./\\-]*', src):
            raise ValueError('invalid configuration')
        src = src.replace('/', '\\')
        return f'if not exist "{src}\\" exit /b {SRC_MISSING}'
    return f'test -d {source_path(host["src"])} || exit {SRC_MISSING}'


def source_path(src):
    if src.startswith('~/'):
        return '"$HOME"/' + shlex.quote(src[2:])
    return shlex.quote(src)


WSL_RUNNER = 'pg-spawnd steps'
SHELL_SYNTAX = re.compile(r'[;&|<>$`(){}\\\n]')


def wsl_distro(host):
    distro = host.get('wsl_distro')
    if distro is not None and not re.fullmatch(r'[A-Za-z0-9_.][A-Za-z0-9_.-]*', distro):
        raise ValueError('invalid WSL distribution')
    return distro


def wsl_path(host):
    """Read an optional guest PATH safe as a single word in the Windows SSH shell."""
    env = host.get('env', {})
    if isinstance(env, dict):
        if 'PATH' not in env:
            return None
        path = env['PATH']
        if isinstance(path, str) and re.fullmatch(r'/[A-Za-z0-9_./+-]*(?::/[A-Za-z0-9_./+-]*)*', path):
            return path
    raise ValueError('invalid WSL PATH')


def plan_body(script, steps=None, **plan):
    """The JSON step plan for `pg-spawnd steps`: `steps`, or the one argv of a simple `script`."""
    if steps is None:
        if SHELL_SYNTAX.search(script):
            raise ValueError('compound script needs a step plan')
        steps = [{'argv': shlex.split(script)}]
    return json.dumps({**plan, 'steps': steps}).encode()


def invocation(host, script, steps=None, **plan):
    """The remote command and its stdin: a script for a POSIX login shell, or a step plan.

    `wsl.exe --exec` runs no login shell. Set PATH before starting the step runner so it and
    its guest tools can use user-installed binaries. The plan travels as JSON on stdin.
    """
    distro = wsl_distro(host)
    if distro is None:
        return script, None
    path = wsl_path(host)
    env = f'/usr/bin/env PATH={path} ' if path is not None else ''
    if path is not None:
        plan['host_env_defaults'] = True
    return f'wsl.exe --distribution {distro} --exec {env}{WSL_RUNNER}', plan_body(script, steps, **plan)


def host_invocation(host, *, query=False):
    """Same source probe for both callers; Windows hosts keep their cmd.exe text."""
    module = ['python3', '-m', 'plangraph.spawner.remote_ps']
    if 'win_src' in host:
        return host_command(host, query=query), None
    steps = []
    if 'src' in host:
        steps.append({'argv': ['test', '-d', host['src']], 'fail_code': SRC_MISSING})
    if query:
        steps.append({'argv': module, 'env': {**({'PYTHONPATH': host['src']} if 'src' in host else {}),
                                              **state_env(host)}}
                     if 'src' in host or host.get('state_dir') else {'argv': module})
    return invocation(host, host_command(host, query=query), steps)


def host_command(host, *, query=False):
    """Build the same source probe for both callers (the POSIX or cmd.exe script)."""
    module = 'python3 -m plangraph.spawner.remote_ps'
    if 'win_src' in host:
        command = source_check(host)
        if query:
            command = f'({command})'
            src = host['win_src'].replace('/', '\\')
            state = host.get('state_dir')
            if state:
                command += f' & set "{STATE_ENV}={state.replace("/", chr(92))}"'
            command += (f' & set "PYTHONPATH={src}"&& '
                        'python -m plangraph.spawner.remote_ps')
        return command
    command = source_check(host) if 'src' in host else ''
    if query:
        env = f'{STATE_ENV}={shlex.quote(host["state_dir"])} ' if host.get('state_dir') else ''
        command += f'; {env}PYTHONPATH={source_path(host["src"])} {module}' if command else env + module
    return command


def exit_reason(code):
    return {0: None, SRC_MISSING: 'host src missing', 255: 'host unreachable'}.get(
        code, 'host query failed')


def query_host(host, timeout):
    cursor = host.get('lifecycle_cursor')
    day = host.get('coverage_day')
    if day is not None:
        argv = ['pg-spawnd', 'attempt-coverage-input', day]
    elif cursor is not None:
        argv = ['pg-spawnd', 'runs', '--changed-since', str(cursor)]
    else:
        argv = None
    if argv is None:
        command, plan = host_invocation(host, query=True)
    else:
        script = shlex.join(argv)
        if state_env(host):
            script = (f'set "{STATE_ENV}={host["state_dir"].replace("/", chr(92))}"&& {script}'
                      if 'win_src' in host
                      else f'{STATE_ENV}={shlex.quote(host["state_dir"])} {script}')
        command, plan = invocation(host, script, [{'argv': argv, 'env': state_env(host)}
                                                   if state_env(host) else {'argv': argv}])
    with subprocess.Popen(
        ['ssh', '-o', 'BatchMode=yes', '-o', 'ConnectTimeout=2',
         '--', host['target'], command],
        stdin=subprocess.DEVNULL if plan is None else subprocess.PIPE,
        stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
        ) as process:
        deadline = time.monotonic() + timeout
        output = bytearray()
        pending = memoryview(plan or b'')
        try:
            with selectors.DefaultSelector() as selector:
                selector.register(process.stdout, selectors.EVENT_READ)
                if plan is not None:
                    # Nonblocking writes in the same loop: a reader that never drains stdin,
                    # even through a descendant that outlives the child, cannot pass the deadline.
                    os.set_blocking(process.stdin.fileno(), False)
                    selector.register(process.stdin, selectors.EVENT_WRITE)
                reading = True
                while reading:
                    remaining = deadline - time.monotonic()
                    events = selector.select(max(0, remaining))
                    if remaining <= 0 or not events:
                        raise TimeoutError('host query failed')
                    for key, _ in events:
                        if key.fileobj is process.stdin:
                            try:
                                pending = pending[os.write(key.fd, pending[:65536]):]
                            except BlockingIOError:
                                continue
                            except OSError:
                                pending = pending[len(pending):]  # The exit status names the failure.
                            if not pending:
                                selector.unregister(process.stdin)
                                process.stdin.close()
                            continue
                        buffer = output
                        chunk = os.read(key.fd, min(65536, MAX_OUTPUT + 1 - len(buffer)))
                        buffer.extend(chunk)
                        if len(buffer) > MAX_OUTPUT:
                            raise ValueError('host query failed')
                        if not chunk:
                            selector.unregister(key.fileobj)
                            reading = False
            code = process.wait(timeout=max(0, deadline - time.monotonic()))
            reason = exit_reason(code)
            if reason:
                raise HostQueryError(reason, code=code)
            return output.decode('utf-8', errors='replace')
        finally:
            if process.poll() is None:
                process.kill()
            process.wait()


def host_timeout(host):
    """The query budget of one host; a WSL or Windows hop gets a longer one."""
    slow = 'wsl_distro' in host or 'win_src' in host
    return TIMEOUT * SLOW_HOST_FACTOR if slow else TIMEOUT


def registry_sources(directory):
    """Checkout paths from the host registry: (by id or alias, by SSH target), keys lower-cased.

    The registry is the one source of a host's checkout path: a stale `ps-hosts.json` must not
    make a healthy host report `host src missing`. An id or alias names one host. An SSH
    target can be shared (a Windows host and its WSL guest), so it is kept as a list and used
    only when it names exactly one host with the configured transport and WSL distribution. No readable, valid
    registry gives empty maps and the configured paths stand.
    """
    from plangraph.fleet_sync import genconfig
    names, targets = {}, {}
    try:
        registry = json.loads((directory / 'hosts.json').read_text())
        derived = {entry['name']: entry
                   for entry in genconfig.generate(registry)['ps-hosts.json']['hosts']}
        for entry in registry['hosts']:
            found = derived.get(entry['id'])
            if found is None:
                continue
            for key in (entry['id'], *entry.get('aliases', [])):
                if names.setdefault(key.lower(), found) is not found:
                    names[key.lower()] = None  # two hosts claim the name: use neither
            targets.setdefault((entry.get('ssh_target') or entry['id']).lower(), []).append(found)
    except (OSError, ValueError, KeyError, TypeError, AttributeError):
        return {}, {}
    return names, targets


def _registry_entry(host, sources):
    names, targets = sources
    if (found := names.get(str(host.get('name')).lower())) is not None:
        return found
    # A shared target hosts several guests: only the entry with the configured transport (direct,
    # Windows, or the same WSL distribution) can stand in for the configured host.
    same_transport = [entry for entry in targets.get(str(host.get('target')).lower(), [])
                      if ('win_src' in entry, entry.get('wsl_distro')) ==
                      ('win_src' in host, host.get('wsl_distro'))]
    return same_transport[0] if len(same_transport) == 1 else None


def configured_hosts(*, require_inventory=False):
    path = Path(os.environ.get('XDG_CONFIG_HOME') or Path.home() / '.config')
    try:
        data = json.loads((path / 'plangraph' / 'ps-hosts.json').read_text())
    except FileNotFoundError:
        if require_inventory:
            raise ValueError('review fleet host inventory is missing') from None
        return []
    hosts = data['hosts']
    if not isinstance(hosts, list):
        raise ValueError('invalid ps host configuration')
    validated = []
    for host in hosts:
        if (not isinstance(host, dict)
                or not isinstance(host.get('name'), str)
                or not re.fullmatch(r'[A-Za-z0-9][A-Za-z0-9_.-]{0,62}', host.get('name', ''))
                or not isinstance(host.get('target'), str)
                or not re.fullmatch(r'[A-Za-z0-9_@.:-]+', host['target'])
                 or host['target'].startswith('-')
                 or ('win_src' in host and (
                     not isinstance(host['win_src'], str)
                      or not re.fullmatch(r'[A-Za-z]:[/\\][A-Za-z0-9_ ./\\-]*',
                                         host['win_src'])
                     or 'src' in host or 'wsl_distro' in host))
                or ('src' in host and (
                    not isinstance(host['src'], str)
                     or not re.fullmatch(r'(?:/|~/)[A-Za-z0-9_ ./-]*', host['src'])))
                or ('wsl_distro' in host and (
                    not isinstance(host['wsl_distro'], str)
                    or not re.fullmatch(r'[A-Za-z0-9_.][A-Za-z0-9_.-]*',
                                        host['wsl_distro'])
                    or not isinstance(host.get('src'), str)
                     or not re.fullmatch(r'/[A-Za-z0-9_ ./-]*', host['src'])))):
            validated.append(dict(name='invalid-config', invalid=True))
        else:
            validated.append(host)
    sources = registry_sources(path / 'plangraph')
    for index, host in enumerate(validated):
        if host.get('invalid'):
            continue
        entry = _registry_entry(host, sources)
        if entry:
            fields = ('src', 'win_src', 'wsl_distro', 'state_dir', 'env')
            host = {**{k: v for k, v in host.items() if k not in fields},
                    **{k: entry[k] for k in fields if k in entry}}
        # The effective entry is validated, whichever file its values came from.
        try:
            if 'wsl_distro' in host:
                wsl_path(host)
        except ValueError:
            host = dict(name='invalid-config', invalid=True)
        validated[index] = host if state_dir_ok(host) else dict(name='invalid-config', invalid=True)
    return validated


# A query (host entry) has at most one transport at a time: a caller that finds one in flight shares its result
# instead of starting another, and at most MAX_WORKERS transports are in flight across every
# caller. A transport whose caller gave up is "stuck": it keeps running (a thread cannot be
# cancelled) but frees its slot, so it cannot starve other hosts; its host is not queried again
# until it ends, so threads never exceed the number of configured hosts.
GRACE = 1  # seconds beyond a host's budget before its caller stops waiting
_SLOTS = threading.Condition()
_state = dict(in_flight=0, flights={}, stuck={})


def _join_or_claim(key, budget):
    """Under the lock: the flight to share, or a new one that holds a slot; None when refused."""
    deadline = time.monotonic() + budget + GRACE
    with _SLOTS:
        while True:
            stuck = _state['stuck']
            for old in [old for old, thread in stuck.items() if not thread.is_alive()]:
                del stuck[old]
            if key in stuck:
                return None
            if key in _state['flights']:
                return _state['flights'][key], False
            if _state['in_flight'] < MAX_WORKERS:
                flight = dict(outcome=[], done=threading.Event(), thread=None)
                _state['flights'][key] = flight
                _state['in_flight'] += 1
                return flight, True
            remaining = deadline - time.monotonic()
            if remaining <= 0 or not _SLOTS.wait(remaining):
                return None


def _bounded(host, transport):
    """Run one host's transport in a daemon thread and give up after its budget.

    A transport that never returns must not outlive the call: executor workers are joined at
    interpreter exit, a daemon thread is not, so `ps` prints and exits while it stays blocked.
    """
    budget = host_timeout(host)
    name = str(host.get('name'))
    # Results are shared only between identical queries (target, paths, state directory, cursor),
    # never by display label.
    key = json.dumps(host, sort_keys=True, default=str)
    claimed = _join_or_claim(key, budget)
    if claimed is None:
        raise TimeoutError('host query failed')
    flight, owner = claimed
    outcome = flight['outcome']
    if owner:
        def run():
            try:
                outcome.append((True, transport(host, budget)))
            except BaseException as exc:  # handed to the caller, which classifies it
                outcome.append((False, exc))
            finally:
                flight['done'].set()
                with _SLOTS:
                    if _state['stuck'].get(key) is threading.current_thread():
                        del _state['stuck'][key]
                    _SLOTS.notify_all()

        thread = threading.Thread(target=run, daemon=True, name='ps-transport-' + name)
        try:
            thread.start()
            thread.join(budget + GRACE)  # the transport's own deadline answers first when it holds
        finally:
            with _SLOTS:
                _state['in_flight'] -= 1
                _state['flights'].pop(key, None)
                if thread.is_alive():
                    _state['stuck'][key] = thread
                    flight['done'].set()  # callers sharing this flight stop waiting with no result
                _SLOTS.notify_all()
    else:
        flight['done'].wait(budget + GRACE)
    if not outcome:
        raise TimeoutError('host query failed')
    done, value = outcome[0]
    if not done:
        raise value
    return value


def _fetch(host, transport):
    try:
        if host.get('invalid'):
            return [dict(host=host['name'], status='unknown', reason='host query failed')]
        try:
            payload = _bounded(host, transport)
        except Exception as exc:
            error = type(exc).__name__
            if isinstance(exc, HostQueryError) and type(exc.code) is int and 0 <= exc.code <= 255:
                error += f' (SSH exit {exc.code})'
            return [dict(host=host['name'], status='unknown', reason=safe_reason(exc),
                         error=safe_diagnostic(error))]
        data = json.loads(payload)
        rows = data['runs']
        if not isinstance(rows, list):
            raise ValueError()
        clean = []
        for row in rows:
            if isinstance(row, dict) and is_terminal(row.get('status')):
                continue
            if (not isinstance(row, dict)
                    or not all(k in row for k in ('run_id', 'host', 'status'))
                    or any(type(row[k]) not in FIELD_TYPES[k]
                           for k in FIELDS if k in row)
                    or not 1 <= len(row['host']) <= 253
                    or not row['run_id']
                    or ('item_keys' in row and (
                        not 1 <= len(row['item_keys']) <= MAX_BATCH_KEYS
                        or not all(valid_item(key) for key in row['item_keys'])))
                    or any(any(ord(c) < 32 or 127 <= ord(c) <= 159 or
                               0xD800 <= ord(c) <= 0xDFFF for c in row[k])
                           for k in FIELDS if k in row and isinstance(row[k], str))):
                raise ValueError()
            clean.append(dict({k: row[k] for k in FIELDS if k in row}, host=host['name']))
        return clean
    except Exception:
        return [dict(host=host['name'], status='unknown', reason='host query failed')]


def list_runs(local, *, transport=query_host):
    try:
        hosts = configured_hosts()
    except (OSError, ValueError, KeyError, TypeError):
        # Keep local rows, but distinguish broken configuration from no hosts.
        return list(local) + [dict(host='invalid-config', status='unknown',
                                   reason='host query failed')]
    if not hosts:
        return local
    pool = None
    try:
        pool = ThreadPoolExecutor(max_workers=min(MAX_WORKERS, len(hosts)))
        futures = [pool.submit(_fetch, host, transport) for host in hosts]
        # One hung host must not hold the others: past the longest budget it is listed as failed.
        waves = -(-len(hosts) // pool._max_workers)
        wait(futures, timeout=waves * (max(host_timeout(host) for host in hosts) + GRACE) + GRACE)
        rows = [row for host, future in zip(hosts, futures)
                for row in (future.result() if future.done() else [dict(
                    host=host['name'], status='unknown', reason='host query failed',
                    error='TimeoutError')])]
        return list(local) + rows
    except RuntimeError:
        return list(local) + [dict(host=h['name'], status='unknown',
                                  reason='host query failed') for h in hosts]
    finally:
        if pool is not None:
            pool.shutdown(wait=False, cancel_futures=True)


_LIFECYCLE_PUBLISHER = 'PLANGRAPH_LIFECYCLE_PUBLISHER'


def lifecycle_command(state, *args, timeout=10, **kwargs):
    from plangraph.fleet_snapshot import _projection_binary
    binary = os.environ.get(_LIFECYCLE_PUBLISHER) or _projection_binary()
    return subprocess.run([binary, *args], check=True, timeout=timeout,
                          env=dict(os.environ, PLANGRAPH_SPAWN_STATE=str(state)), **kwargs)

def attempt_coverage_inputs(state, day, *, transport=query_host):
    """Collect the same closed UTC day from the local and configured remote hosts."""
    def decode(payload):
        result = json.loads(payload)
        if result['day'] != day or not all(isinstance(result[k], list) for k in ('runs', 'fleet')):
            raise ValueError('invalid attempt coverage input')
        return result

    evidence = decode(lifecycle_command(state, 'attempt-coverage-input', day,
                                        stdout=subprocess.PIPE).stdout)

    def fetch(host):
        if host.get('invalid'):
            raise ValueError('invalid attempt coverage host configuration')
        return decode(transport(dict(host, coverage_day=day), host_timeout(host)))

    with ThreadPoolExecutor(max_workers=MAX_WORKERS) as pool:
        for remote in pool.map(fetch, configured_hosts()):
            for source in ('runs', 'fleet'):
                evidence[source].extend(remote[source])
    return evidence


def publish_run_record(state, path, body):
    if os.environ.get(_LIFECYCLE_PUBLISHER):
        # A configured publisher owns publication. A failure leaves its
        # journal obligation recoverable instead of replacing the projection.
        lifecycle_command(state, 'record-publish', input=body, text=True,
                          encoding='utf-8', errors='replace')
    else:
        from .private_io import atomic_write_private
        atomic_write_private(path, body)


def changed_runs(state, bookmark, *, transport=query_host, review_fleet=False):
    """Read independent host cursors; a failed host keeps its last bookmark."""
    if not isinstance(bookmark, dict) or set(bookmark) - {'local', 'hosts'}:
        raise ValueError('changed-since needs a local cursor and a map of host cursors')
    host_cursors = bookmark.get('hosts', {})
    if not isinstance(host_cursors, dict):
        raise ValueError('invalid lifecycle host cursors')
    cursors = [bookmark.get('local', 0), *host_cursors.values()]
    if any(type(c) is not int or not 0 <= c < 2**64 for c in cursors):
        raise ValueError('invalid lifecycle cursor')

    def decode(payload, cursor):
        page = json.loads(payload)
        rows = page['rows']
        if (not isinstance(rows, list) or len(rows) > 100 or
                any(type(row.get('seq')) is not int or row['seq'] != cursor + i
                    for i, row in enumerate(rows, 1)) or
                page['next_cursor'] != cursor + len(rows) or type(page['more']) is not bool):
            raise ValueError('invalid lifecycle page')
        return page

    local = bookmark.get('local', 0)
    local_page = decode(lifecycle_command(state, 'runs', '--changed-since', str(local),
                                          stdout=subprocess.PIPE).stdout, local)

    def fetch(host):
        cursor = host_cursors.get(host['name'], 0)
        try:
            if host.get('invalid'):
                raise ValueError('invalid host')
            return decode(transport(dict(host, lifecycle_cursor=cursor), host_timeout(host)), cursor)
        except (OSError, ValueError, TypeError, KeyError, AttributeError, subprocess.SubprocessError):
            return {'error': 'host lifecycle query failed'}

    hosts = configured_hosts(require_inventory=True) if review_fleet else configured_hosts()
    if review_fleet and len({host['name'] for host in hosts}) != len(hosts):
        raise ValueError('duplicate host in review fleet inventory')
    with ThreadPoolExecutor(max_workers=MAX_WORKERS) as pool:
        pages = dict(zip((host['name'] for host in hosts), pool.map(fetch, hosts)))
    next_hosts = dict(host_cursors)
    next_hosts.update({name: page['next_cursor'] for name, page in pages.items() if 'next_cursor' in page})
    return {'local': local_page, 'hosts': pages,
            'next_cursor': {'local': local_page['next_cursor'], 'hosts': next_hosts}}


def refreshed_remotely(record):
    """Select records whose terminal evidence lives on the target."""
    return (record.get('run_kind') == 'native-codex' or record.get('role') in ('review', 'check')
            or isinstance(record.get('placed_checkout'), str))


def placed_checkout_receipt(record, host):
    """Expose the final commit and a fetch command from the worker's registered Git store."""
    from urllib.parse import quote
    head = (record.get('completion') or {}).get('head_sha')
    if not isinstance(head, str) or not re.fullmatch(r'[0-9a-f]{40}|[0-9a-f]{64}', head):
        return record
    branch = (record.get('run_worktree') or {}).get('branch')
    if not isinstance(branch, str) or not branch:
        return record
    if wsl_distro(host):
        # The step plan carries the repository path without Windows shell quoting.
        argv = ['git', 'bundle', 'create', '-', 'refs/heads/' + branch]
        remote, body = invocation(host, '', [{'argv': argv}], cwd=record['placed_checkout'])
        sender = shlex.join(['printf', '%s', body.decode('utf-8')])
        ssh = shlex.join(['ssh', '--', host['ssh'], remote])
        fetch = (f'(bundle=$(mktemp) && trap \'rm -f -- "$bundle"\' EXIT && '
                 f'{sender} | {ssh} > "$bundle" && git fetch -- "$bundle" {head})')
        return dict(record, head_sha=head, fetch_cmd=fetch)
    repository = 'ssh://' + host['ssh'] + quote(record['placed_checkout'], safe='/')
    return dict(record, head_sha=head, fetch_cmd=shlex.join(['git', 'fetch', '--', repository, head]))


def native_receipt(record):
    """Keep target process evidence and the current round on an origin receipt."""
    if record.get('overflow_remote') and refreshed_remotely(record):
        record['origin_receipt'] = True
        identity = {key: record.pop(key) for key in list(record)
                    if key in ('pid', 'pid_start', 'job_id', 'job_name', 'escapees')
                    or key.startswith('supervisor_')}
        if identity:
            record['remote_process'] = dict(record.get('remote_process') or {}, **identity)
        previous = record.get('resume_from')
        if record.get('status') == 'running' and isinstance(previous, dict):
            for field in ('ended', 'exit_code', 'reason', 'error', 'result', 'status_line'):
                record.pop(field, None)
            previous_head = previous.get('head')
            if record.get('final_head') == previous_head:
                record.pop('final_head', None)
            for field in ('review', 'fast_checks', 'review_base'):
                evidence = record.get(field)
                if isinstance(evidence, dict) and evidence.get('head') == previous_head:
                    record.pop(field)
    return record


def native_result(record, *, verb='result', message=None, seat_group=None, scope_json=False):
    """Run a bounded native control request on the overflow target."""
    from plangraph.keeper.credential_guard import mask
    try:
        if verb not in ('result', 'cancel', 'steer', 'resume'):
            raise ValueError('unsupported native control verb')
        from .overflow import placement_config, registry_caps
        host = placement_config(registry_caps())['hosts'][record['host']]
        run_id = record['run_id']
        if not re.fullmatch(r'run-[A-Za-z0-9]+', run_id):
            raise ValueError('invalid run id')
        nonce = secrets.token_hex(16)
        begin, end = (f'PLANGRAPH_RECEIPT_{nonce}_{suffix}' for suffix in ('BEGIN', 'END'))
        command = 'cd ' + shlex.quote(host['repo']) + ' && '
        if host.get('env_file'):
            command += 'set -a && . ' + shlex.quote(host['env_file']) + ' >/dev/null 2>&1 && set +a && '
        command += "printf '%s\\n' " + shlex.quote(begin) + ' && '
        state_args = ['--state', host['state_dir']] if host.get('state_dir') else []
        argv = (['pg-spawnd', f'{verb}-local', run_id, *state_args]
                if verb in ('steer', 'resume') else
                ['python3', '-m', 'plangraph.spawner.cli', *state_args, verb, run_id])
        if scope_json and verb == 'steer':
            argv += ['--scope-json']
        if seat_group is not None:
            if verb != 'result' or not re.fullmatch(r'seats-[0-9a-f]{32}', seat_group):
                raise ValueError('invalid remote review group request')
            argv += ['--seat-group', seat_group]
        command += 'PYTHONPATH=' + shlex.quote(host['spawner_src']) + ' ' + shlex.join(argv)
        command += "; printf '\\n%s\\n' " + shlex.quote(end)
        step = {'argv': argv, 'env': {'PYTHONPATH': host['spawner_src']},
                'receipt': {'begin': begin, 'end': end}}
        if verb in ('steer', 'resume'):
            step['stdin_text'] = message
        plan = {'cwd': host['repo'], 'steps': [step]}
        if host.get('env_file'):
            plan['env_file'] = host['env_file']
        command, body = invocation(host, command, plan.pop('steps'), **plan)
        if body is None and verb in ('steer', 'resume'):
            body = message.encode()
        reply = subprocess.run(['ssh', '-o', 'BatchMode=yes', '-o', 'ConnectTimeout=2',
                                '--', host['ssh'], command], capture_output=True, timeout=10,
                               **(dict(text=True, encoding='utf-8', errors='replace') if body is None
                                  else dict(input=body)))
        if body is not None:
            reply.stdout = reply.stdout.decode('utf-8', errors='replace')
        # A terminal nonzero exit is the writer's exit, with a valid JSON record.
        text, _ = mask(reply.stdout)
        lines = text.splitlines()
        if lines.count(begin) != 1 or lines.count(end) != 1 or lines.index(begin) >= lines.index(end):
            raise ValueError('receipt unbracketed')
        remote = json.loads('\n'.join(lines[lines.index(begin) + 1:lines.index(end)]))
        if not isinstance(remote, dict):
            raise ValueError('invalid receipt')
        if verb in ('steer', 'resume'):
            if remote.get('run_id') != run_id or type(remote.get('ok')) is not bool:
                raise ValueError(f'{verb} receipt mismatch')
            return remote
        if (remote.get('run_id') != run_id or remote.get('host') != record.get('host') or remote.get('run_kind') != record.get('run_kind')
                or remote.get('role') != record.get('role')):
            raise ValueError('receipt mismatch')
        if verb == 'result' and record.get('resume_number', 0):
            remote_round = remote.get('resume_number')
            if type(remote_round) is not int or remote_round < record['resume_number']:
                raise ValueError('receipt predates the acknowledged resume')
        if checkout := record.get('placed_checkout'):
            from .notify import spawn_command
            remote = placed_checkout_receipt(dict(remote, placed_checkout=checkout,
                                                   wait_cmd=spawn_command('wait', run_id)), host)
        return native_receipt(dict(remote, host=record['host'], overflow_remote=True,
                    overflow_reason=record.get('overflow_reason'), placement=record.get('placement')))
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError):
        if verb == 'steer':
            return dict(run_id=record['run_id'], ok=False, steered=False, error='steer host route failed')
        if verb == 'resume':
            return dict(run_id=record['run_id'], ok=False,
                        error='resume acknowledgement unavailable; retry the same request')
        return native_receipt(dict(record, remote_query_error='host query failed'))


def resume_run(service, run_id, prompt, *, recheck=False, add_items=(), decision=None):
    """Resume a recorded native writer on its owning host and save the current round."""
    from plangraph.fleet_snapshot import _projection_binary

    prior = service.result(run_id)
    pins = ('host', 'session_id', 'cwd')
    head = prior.get('final_head')
    cancelled = prior.get('status') == 'cancelled'
    round_number = prior.get('resume_number', 0)
    if (prior.get('run_kind') != 'native-codex' or prior.get('role') != 'implement'
            or not all(isinstance(prior.get(key), str) and prior[key] for key in pins)
            or not ((isinstance(head, str) and head) or (cancelled and head is None))):
        raise ValueError('resume requires a native writer record with host, session, worktree and head')
    if (prior.get('status') not in ('completed', 'failed', 'cancelled') or prior.get('ended') is None
            or type(round_number) is not int or not 0 <= round_number < 2**64 - 1):
        raise ValueError('native writer has no ended round to resume')
    if recheck:
        if prompt or not isinstance(head, str) or not re.fullmatch(r'[0-9a-fA-F]{40}', head):
            raise ValueError('recheck needs the recorded head and an empty prompt')
    elif not prompt.strip() or len(prompt.encode()) > MAX_OUTPUT or '\0' in prompt:
        raise ValueError('resume prompt must contain between 1 byte and 1 MiB of text')

    request = json.dumps({**{key: prior[key] for key in pins}, 'final_head': head,
                          'resume_number': round_number, 'prompt': prompt,
                          **({'recheck': True} if recheck else {}),
                          **({'add_items': list(add_items), 'decision': decision} if add_items or decision else {})})
    remote = bool(prior.get('overflow_remote') or prior.get('origin_receipt'))
    if remote:
        ack = native_result(prior, verb='resume', message=request)
    else:
        reply = subprocess.run([_projection_binary(), 'resume-local', run_id,
                                '--state', str(service.state)], input=request.encode(),
                               capture_output=True, timeout=10)
        if reply.returncode:
            raise ValueError('local resume acknowledgement unavailable; retry the same request')
        ack = json.loads(reply.stdout)
    if not isinstance(ack, dict) or ack.get('run_id') != run_id:
        raise ValueError('invalid native resume acknowledgement')
    if ack.get('ok') is False and isinstance(ack.get('error'), str):
        return ack
    started = ack.get('started')
    new_round = ack.get('resume_number')
    if (ack.get('ok') is not True or type(new_round) is not int or new_round != round_number + 1
            or type(started) not in (int, float) or not 0 < started < math.inf):
        raise ValueError('invalid native resume acknowledgement')
    current = service.result(run_id)
    if not remote or current.get('resume_number', 0) >= new_round:
        return current

    previous = dict(head=head, status=prior['status'],
                    started=prior.get('started'), ended=prior['ended'],
                    exit_code=prior.get('exit_code'))
    running = dict(prior, status='running', started=started, overflow_remote=True,
                   resume_number=new_round, review_rounds=0, resume_from=previous)
    for field in ('round_stop', 'round_counts', 'review_test_status', 'pushed',
                  'push_failures', 'ledger_error', 'remote_query_error', 'remote_process',
                  'quota_limited', 'quota_record_error'):
        running.pop(field, None)
    running = native_receipt(running)
    service._save(running)
    return running


def steer_run(service, run_id, message, host=None, *, add_items=(), decision=None):
    """Route a steer to its target using the native run receipt or named host."""
    from plangraph.fleet_snapshot import _projection_binary
    refused = lambda reason: dict(run_id=run_id, ok=False, steered=False, error=reason)
    if not isinstance(run_id, str) or not re.fullmatch(r'run-[A-Za-z0-9]{1,64}', run_id):
        return refused('unknown run id')
    if not isinstance(message, str) or not message.strip() or len(message.encode()) > 16384 or '\0' in message:
        return refused('steer message must contain between 1 byte and 16 KiB of text')
    typed = bool(add_items or decision is not None)
    if typed and not isinstance(add_items, (list, tuple)):
        return refused('add_items must be an array of item keys')
    wire = json.dumps(dict(message=message, add_items=list(add_items), decision=decision)) if typed else message
    try:
        record = service.result(run_id)
    except ValueError:
        record = None
    if record and not (record.get('overflow_remote') or record.get('origin_receipt')) and host in (None, record.get('host')):
        argv = [_projection_binary(), 'steer-local', run_id, '--state', str(service.state)]
        if typed:
            argv.append('--scope-json')
        reply = subprocess.run(argv, input=wire.encode(), capture_output=True, timeout=30 if typed else 10)
        if reply.returncode:
            return refused('local steer command failed')
        try:
            return json.loads(reply.stdout)
        except ValueError:
            return refused('local steer command returned no receipt')
    if host is None and record:
        host = record.get('host')
    if host is None:
        hosts = {row['host'] for row in list_runs([]) if row.get('run_id') == run_id}
        if len(hosts) != 1:
            return refused('steer host is ambiguous' if hosts else 'unknown run id')
        host = hosts.pop()
    return native_result(dict(run_id=run_id, host=host), verb='steer', message=wire,
                         **({'scope_json': True} if typed else {}))


def collect_local(state):
    # Local-only protocol endpoint: never invoke ps (which would fan out again).
    from .stall_watchdog import read_runs
    return {'runs': [{k: r[k] for k in FIELDS if k in r} for r in read_runs(state)
                     if not is_terminal(r.get('status'))]}


if __name__ == '__main__':
    from .service import SpawnService
    print(json.dumps(collect_local(SpawnService().state)))
