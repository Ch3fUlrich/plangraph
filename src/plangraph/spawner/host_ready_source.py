"""Probe the source paths actually configured for spawner and remote ps.

Also holds the host-readiness disk helpers (cargo cache roots, work drives, floor alarm)."""
from datetime import datetime, timezone
from contextlib import ExitStack, contextmanager, suppress
from contextvars import ContextVar
import errno
import json
import math
import os
from pathlib import Path
import re
import shlex
import shutil
import stat
import subprocess
import time

from . import doctor as host_doctor
from .doctor import clean
from .private_io import atomic_write_private
from .remote_ps import configured_hosts

BUILD_MOUNTS, BUILD_PIN = 'PLANGRAPH_BUILD_MOUNTS', 'PLANGRAPH_ADMITTED_CARGO_TARGET'
CARGO_BUILD, CARGO_ADMISSION = ContextVar('cargo_build', default=None), ContextVar('cargo_admission', default=None)
BUILD_PROBE_ERROR = 'disk_low: build target probe failed'


@contextmanager
def capture_cargo_admission(options):
    token = CARGO_ADMISSION.set(options)
    try:
        yield
    finally:
        CARGO_ADMISSION.reset(token)


def build_target_binary():
    from plangraph.fleet_snapshot import _projection_binary
    if os.environ.get('CARGO_MANIFEST_DIR') and (jail := os.environ.get('PG_JAIL_BIN')):
        built = Path(jail).parent / ('pg-spawnd.exe' if os.name == 'nt' else 'pg-spawnd')
        if built.is_absolute() and built.is_file() and os.access(built, os.X_OK):
            return str(built)
    return _projection_binary()


def placement_reply(raw):
    row = json.loads(raw)
    if (not isinstance(row, dict) or row.get('schema') != 1
            or not Path(row.get('primary', '')).is_absolute() or not isinstance(row.get('skipped'), list)
            or not {'mount', 'device', 'inode', 'samples', 'free_bytes', 'total_bytes'} <= row.keys()):
        raise ValueError(BUILD_PROBE_ERROR)
    mount = row['mount']
    if mount is not None and (not Path(mount).is_absolute() or type(row['device']) is not int
                              or type(row['inode']) is not int or not isinstance(row['samples'], list)):
        raise ValueError(BUILD_PROBE_ERROR)
    return row


def build_target(*, pin=None, inventory=False, inherit=True):
    """Resolve placement through the installed Rust projection on this host."""
    env = dict(os.environ)
    try:
        argv = [build_target_binary(), 'host', 'build-target']
        if inventory:
            argv.append('--inventory')
        elif pin is not None or (inherit and BUILD_PIN in env):
            argv.append('--pin')
            if pin is not None:
                env[BUILD_PIN] = json.dumps(pin)
        reply = subprocess.run(argv, env=env, capture_output=True, text=True, encoding='utf-8', errors='replace', timeout=15)
    except (OSError, RuntimeError, subprocess.SubprocessError):
        raise OSError(BUILD_PROBE_ERROR) from None
    if reply.returncode == 2 and reply.stderr.startswith('disk_low:') and not reply.stdout:
        raise OSError(reply.stderr.rstrip('\n'))
    if reply.returncode:
        raise OSError(BUILD_PROBE_ERROR)
    try:
        return json.loads(reply.stdout) if inventory else placement_reply(reply.stdout)
    except (TypeError, ValueError):
        raise OSError(BUILD_PROBE_ERROR) from None


def check_build_pin(pin):
    if pin and pin['mount'] is not None:
        build_target(pin=pin)


def mounted_target(pin, target):
    return bool(pin and pin['mount'] and Path(target).is_relative_to(Path(pin['primary']).parent))


@contextmanager
def build_parent(pin, path):
    """Open managed directories underneath the verified mount, retaining the descriptors."""
    check_build_pin(pin)
    mount = Path(pin['mount'])
    reason = f'disk_low: pinned work mount unavailable: {mount}'
    flags = os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC
    relative = Path(path).relative_to(mount).parts
    if not relative or relative[0] != 'plangraph' or '..' in relative:
        raise OSError(reason)
    with ExitStack() as stack:
        try:
            fd = os.open(mount, flags)
            stack.callback(os.close, fd)
            info = os.fstat(fd)
            if (info.st_dev, info.st_ino) != (pin['device'], pin['inode']):
                raise OSError(reason)
            for part in relative:
                try:
                    os.mkdir(part, dir_fd=fd)
                except FileExistsError:
                    pass
                fd = os.open(part, flags, dir_fd=fd)
                stack.callback(os.close, fd)
                if os.fstat(fd).st_dev != pin['device']:
                    raise OSError(reason)
        except OSError:
            raise OSError(reason) from None
        yield fd


class MountedLease(ExitStack):
    def fileno(self):
        return self.lock_fd


def mounted_lease(pin, target, exclusive):
    import fcntl
    with MountedLease() as stack:
        parent = stack.enter_context(build_parent(pin, target.parent))
        path = target.name + '.plangraph-lock'
        flags = os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW | os.O_CLOEXEC | os.O_NONBLOCK
        fd = os.open(path, flags, 0o666, dir_fd=parent)
        stack.callback(os.close, fd)
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode) or info.st_dev != pin['device']:
            raise OSError(f'disk_low: pinned work mount unavailable: {pin["mount"]}')
        try:
            fcntl.flock(fd, (fcntl.LOCK_EX if exclusive else fcntl.LOCK_SH) | fcntl.LOCK_NB)
        except OSError as exc:
            if exc.errno not in (errno.EAGAIN, errno.EWOULDBLOCK):
                raise
            return None, exc, dict(device=info.st_dev, inode=info.st_ino)
        check_build_pin(pin)
        if not exclusive:
            stack.enter_context(build_parent(pin, target))
        lease = stack.pop_all()
        lease.lock_fd = fd
        return lease, None, None


def check_sources(name, config, command, fail):
    sources = [(config.get('ssh'), config['spawner_src'], False if config.get('registry') else True)]
    ok = True
    matched = bool(config.get('local'))
    seen_hosts = []
    try:
        for host in configured_hosts():
            if host['name'] != name:
                continue
            matched = True
            if host in seen_hosts:
                continue
            seen_hosts.append(host)
            if (host.get('invalid') or 'win_src' in host
                    or host.get('wsl_distro') != config.get('wsl_distro')):
                fail('src_config', 'unsupported_or_invalid')
                ok = False
                continue
            sources.append((host['target'], host.get('src'), False))
    except (OSError, ValueError, KeyError, TypeError):
        fail('src_config', 'unreadable')
        ok = False
    else:
        if not matched:
            fail('src_config', 'missing_ps_host')
            ok = False
    seen = []  # Invalid paths may be unhashable; deduplicate before validating.
    for target, source, checkout in sources:
        key = (target, source, checkout)
        if key in seen:
            continue
        seen.append(key)
        if not isinstance(source, str) or not source or (not config.get('local') and not isinstance(target, str)):
            fail('src_config', 'route_or_path_unknown')
            ok = False
            continue
        if target != config.get('ssh'):
            fail('src_config', f"ps target={target!r} and overflow ssh={config['ssh']!r} "
                 'must be the same string')
            ok = False
            continue
        # Expand only the conventional home prefix, never shell syntax from config.
        path = ('"$HOME"/' + shlex.quote(source[2:]) if source.startswith('~/')
                else shlex.quote(source))
        import_path = path + '/src' if checkout else path
        script = (f'if [ ! -d {path} ]; then echo src_missing; '
                  f'elif (cd / && PYTHONPATH={import_path} python3 -c '
                  + shlex.quote('import plangraph') +
                  ') >/dev/null 2>&1; then echo ok; else echo src_import; fi')
        steps = [{'argv': ['test', '-d', source], 'fail_code': 10},
                 {'argv': ['python3', '-c', 'import plangraph'], 'cwd': '/',
                  'env': {'PYTHONPATH': source + '/src' if checkout else source}, 'fail_code': 11},
                 {'argv': ['echo', 'ok']}]
        result = command('src', script, steps, outputs={10: 'src_missing', 11: 'src_import'})
        if result is None:
            ok = False
        elif result.strip() != 'ok':
            label = result.strip() if result.strip() in ('src_missing', 'src_import') else 'src'
            fail(label, 'failed')
            ok = False
    return ok


def windows_cargo_lease(path, exclusive):
    # Shared handles admit concurrent readers; an exclusive cleanup handle
    # cannot open while any run holds a read handle. Closing releases the lease.
    import ctypes
    from ctypes import wintypes
    import msvcrt
    kernel = ctypes.WinDLL('kernel32', use_last_error=True)
    create = kernel.CreateFileW
    create.argtypes = [wintypes.LPCWSTR, wintypes.DWORD, wintypes.DWORD,
                       wintypes.LPVOID, wintypes.DWORD, wintypes.DWORD, wintypes.HANDLE]
    create.restype = wintypes.HANDLE
    handle = create(str(path), 0xC0000000 if exclusive else 0x80000000,
                    0 if exclusive else 1, None, 4, 0x80, None)
    if handle == wintypes.HANDLE(-1).value:
        raise ctypes.WinError(ctypes.get_last_error())
    try:
        fd = msvcrt.open_osfhandle(handle, os.O_RDONLY)
    except BaseException:
        kernel.CloseHandle.argtypes = [wintypes.HANDLE]
        kernel.CloseHandle(handle)
        raise
    return os.fdopen(fd, 'rb')


def _physical_cargo_target(target):
    target = Path(target).absolute()
    if not target.name or '..' in target.parts:
        raise OSError(errno.EINVAL, 'invalid Cargo target', str(target))
    target = target.parent.resolve() / target.name
    if target.is_symlink() or getattr(target, 'is_junction', lambda: False)():
        raise OSError(errno.EINVAL, 'Cargo target leaf must be a plain directory', str(target))
    return target


def _lock_identity(path_or_fd):
    try:
        info = os.fstat(path_or_fd) if isinstance(path_or_fd, int) else os.stat(path_or_fd)
        if info.st_ino:
            return dict(device=info.st_dev, inode=info.st_ino)
    except OSError:
        pass
    return 'unavailable'


def _try_cargo_lock(path, exclusive):
    if os.name == 'nt':
        try:
            return windows_cargo_lease(path, exclusive), None, None
        except OSError as exc:
            if getattr(exc, 'winerror', None) != 32:  # ERROR_SHARING_VIOLATION
                raise
            return None, exc, _lock_identity(path)
    import fcntl
    lease = path.open('a+b')
    try:
        fcntl.flock(lease, (fcntl.LOCK_EX if exclusive else fcntl.LOCK_SH) | fcntl.LOCK_NB)
    except BaseException as exc:
        try:
            if not isinstance(exc, OSError) or exc.errno not in (errno.EAGAIN, errno.EWOULDBLOCK):
                raise
            return None, exc, _lock_identity(lease.fileno())
        finally:
            lease.close()
    return lease, None, None


def lease_holders_note(target, locks='/proc/locks'):
    """'; lease held by pid N[, M]' for the flock holders of the target's lease file, else ''."""
    try:
        info = os.stat(target.with_name(target.name + '.plangraph-lock'))
        rows = Path(locks).read_text(encoding='utf-8').splitlines()
    except (OSError, UnicodeError):
        return ''
    key = f'{os.major(info.st_dev):02x}:{os.minor(info.st_dev):02x}:{info.st_ino}'
    # Holder rows: `N: FLOCK ADVISORY READ|WRITE <pid> <maj:min:inode> 0 EOF`; waiters carry `->`.
    pids = dict.fromkeys(f[4] for f in map(str.split, rows) if len(f) > 5 and f[1] == 'FLOCK' and f[5] == key)
    return '; lease held by pid ' + ', '.join(pids) if pids else ''


def legacy_cache_roots():
    """Per-user caches of earlier layouts, held under the same cap as the shared target."""
    return [(Path.home() / rel).expanduser().absolute()
            for rel in ('.cache/pg-target-po', '.cache/pg-target-warm')]


def pool_slot_roots(primary):
    """Pool slots beside the primary target (`<primary>-pool/slot-N`), as created by cargo_pool."""
    pool = primary.with_name(primary.name + '-pool')
    try:
        return sorted(p for p in pool.glob('slot-*')
                      if p.is_dir() and not p.is_symlink() and '.' not in p.name)
    except OSError:
        return []


def record_disk_floor_alarm(service, free_gb, floor_gb, reason):
    """Persist disk-hygiene.json alarm so heartbeat and keeper observe floor breaches."""
    state = getattr(service, 'state', None)
    if state is None:
        return
    state = Path(state)
    try:
        state.mkdir(parents=True, exist_ok=True)
        payload = dict(
            alarm=True,
            free_bytes=max(0, int(free_gb * (1024 ** 3))),
            floor_bytes=max(0, int(floor_gb * (1024 ** 3))),
            dry_run=False,
            freed_bytes=0,
            actions=[],
            skipped=[],
            error=reason,
            ts=int(time.time()),
        )
        raw = json.dumps(payload)
        atomic_write_private(state / 'disk-hygiene.json', raw)
        with (state / 'disk-hygiene.ndjson').open('a', encoding='utf-8') as f:
            f.write(raw + '\n')
    except OSError:
        pass


def configured_work_drives(policy):
    raw = os.environ.get('PLANGRAPH_WORK_DRIVES')
    drives = json.loads(raw) if raw else policy.get('work_drives')
    if not drives:
        return None
    if not isinstance(drives, list):
        raise ValueError('work_drives must be a list')
    parsed = []
    for entry in drives:
        if not isinstance(entry, dict) or not entry.get('path'):
            raise ValueError('invalid work_drive entry')
        drive_floor = float(entry.get('disk_floor_gb', entry.get('floor_gb', 5)))
        if not math.isfinite(drive_floor) or drive_floor < 0:
            raise ValueError('invalid work_drive floor')
        parsed.append((entry['path'], drive_floor))
    return parsed


def select_drive(drives, cleanup, free_gb, *, check=None):
    """Pick the first drive meeting its floor and any additional filesystem checks.

    When none qualifies, clean up once and retry. Return the selected path or the
    first shortfall as a (free GiB, floor GiB) pair.
    """
    if not drives:
        raise ValueError('select_work_drive select_drive needs at least one drive')

    def pick():
        first_low = None
        for path, floor in drives:
            free = free_gb(path)
            low = (free, floor) if free < floor else check(path) if check else None
            if low is None:
                return path, None
            if first_low is None:
                first_low = low
        return None, first_low

    selected, low = pick()
    if low is not None:
        cleanup()
        return pick()
    return selected, None


def work_drive_checkouts(drives):
    """Resolve configured drive paths that contain a launchable Git checkout."""
    from .prompt_input import resolve_cwd
    from plangraph.routing_errors import ParameterRefused

    checkouts = []
    for path, floor in drives:
        try:
            checkout = resolve_cwd(str(Path(path).expanduser()), None)
        except ParameterRefused:
            continue
        checkouts.append((checkout, floor))
    return checkouts


def admission_shortfall(target, state, policy, floor, free_gb):
    """Probe the Cargo target, state, and both supervisor and run worktree roots."""
    paths = [target]
    if state is not None:
        paths.extend((state, state / 'trees', policy.get('worktree_root') or state / 'worktrees'))
    for path in paths:
        free = free_gb(path)
        if free < floor:
            return free, floor
    return None


def checkout_floor(worktree, drives, default):
    """Prefer the exact checkout's floor, then the first drive on its filesystem."""
    def device(path):
        path = Path(path)
        while not path.exists() and path != path.parent:
            path = path.parent
        return path.stat().st_dev
    try:
        checkout = Path(worktree).expanduser().resolve()
        mine = device(checkout)
    except OSError:
        return default
    device_floor = None
    for path, floor in drives or ():
        try:
            path = Path(path).expanduser().resolve()
            if path == checkout:
                return floor
            if device_floor is None and device(path) == mine:
                device_floor = floor
        except OSError:
            continue
    return default if device_floor is None else device_floor


HOST_TIMEOUT = 120
SERVED_LEGS_INTERVAL = 60 * 60


def served_leg_rows(output):
    """Validate and scrub the remote model-status map before publishing it."""
    rows = json.loads(output)
    if not isinstance(rows, dict):
        raise ValueError("invalid served_legs")
    result = {}
    for leg, row in rows.items():
        if (not re.fullmatch(r'[A-Za-z0-9_.-]+', leg) or not isinstance(row, dict)
                or type(row.get('served')) is not bool or not isinstance(row.get('reason'), str)):
            raise ValueError("invalid served leg")
        result[leg] = dict(served=row['served'], reason=clean(row['reason']))
    return result


def recent_served_legs(path, now):
    """Reuse an hourly host sample across the faster readiness sweeps."""
    try:
        saved = json.loads(path.read_text())
        checked = saved['served_legs_checked_at']
        if 0 <= now - checked < SERVED_LEGS_INTERVAL:
            rows = served_leg_rows(json.dumps(saved['served_legs']))
            return dict(served_legs=rows, served_legs_checked_at=checked)
    except (OSError, ValueError, TypeError, KeyError):
        pass
    return {}


SERVED_LEGS_RECHECK = 5 * 60
SERVED_MISSED_ONCE = 'probe_missed_once'


def settle_served_legs(path, rows, now):
    """Keep a served leg served after one failed probe and sample again soon.

    A single slow or lost reply must not take a leg out of routing for the whole hourly interval:
    only a second failure in a row marks it unserved. A leg that is not listed on the host stays
    unserved at once. Returns the rows to record and the time to record them as checked.
    """
    try:
        previous = served_leg_rows(json.dumps(json.loads(path.read_text())['served_legs']))
    except (OSError, ValueError, TypeError, KeyError):
        previous = {}
    kept = {leg: row for leg, row in rows.items()
            if not row['served'] and row['reason'] != 'not_listed' and previous.get(leg, {}).get('served')
            and previous[leg]['reason'] != SERVED_MISSED_ONCE}
    if not kept:
        return rows, now
    return {**rows, **{leg: dict(served=True, reason=SERVED_MISSED_ONCE) for leg in kept}}, now - SERVED_LEGS_INTERVAL + SERVED_LEGS_RECHECK


def served_digest(records):
    """Summarize each host's most recent model probe results."""
    parts = []
    for record in sorted(records, key=lambda row: row['host']):
        rows = record.get('served_legs')
        if rows is None:
            continue
        failed = [f"{leg} {row['reason']}" for leg, row in sorted(rows.items()) if not row['served']]
        summary = f"{record['host']} {len(rows) - len(failed)}/{len(rows)}"
        if failed:
            summary += ' (' + '; '.join(failed) + ')'
        parts.append(summary)
    return 'legs served per host: ' + '; '.join(parts) if parts else None


def python_test_tools(measure, fail, prefix, repo, unit=None, spawner=None):
    """Run pre_push_report on the host and report missing pytest/xdist or a writable umask."""
    command = prefix + 'host_ready --test-tools ' + shlex.quote(repo)
    if unit:
        command += ' --unit ' + shlex.quote(unit)
    plan = spawner(command[len(prefix):]) if spawner else {}
    report = measure('python', command, json.loads, **plan)
    if report is None:
        return False
    missing = [m for m in report['missing'] if m in ('pytest', 'xdist')]
    if missing:
        fail('python', 'missing ' + ' '.join(missing))
    if unit and report['unit_umask'] is None:
        fail('umask', f'unit umask of {unit} unavailable')
    for label, value in (('umask', report['umask']), ('unit umask', report['unit_umask'])):
        if value is not None and int(value, 8) & 0o022 != 0o022:
            fail('umask', f'{label} {value} leaves new files group- or other-writable')
    return not missing


def doctor_timeout(report):
    """Name a doctor timeout eligible for retry and readiness grace."""
    ok, rows = report
    failed = [row for row in rows if row['status'] == 'fail']
    if not ok and len(failed) == 1:
        row = failed[0]
        detail = row.get('detail')
        if (row['name'] in ('mcp_spawner', 'mcp_keeper') and isinstance(detail, str)
                and detail.startswith('TimeoutError:')):
            return 'doctor.' + row['name'] + ': timeout'
    return None


def recent_clean_readiness(path, name):
    """Grace requires a clean sample from this host in the preceding five minutes."""
    try:
        previous = json.loads(path.read_text())
        age = (datetime.now(timezone.utc) - datetime.fromisoformat(previous['checked_at'])).total_seconds()
        return (previous['host'] == name and previous['ok'] is True and
                not previous.get('soft_failures') and 0 <= age <= 300)
    except (OSError, ValueError, KeyError, TypeError):
        return False


def probe_host(name, config, state, runner, timeout, *, persist):
    """Measure and publish readiness using this host's configured command transport."""
    record = dict(host=name, ok=False, checked_at=None, failures=[], reachable=False,
                  mem_available_mb=None, disk_free_gb=None, checkout_sha=None,
                  main_sha=None, doctor_ok=None, keeper_ok=None,
                  spawner_session=None, live_runs=None, behind_main=None,
                  src_ok=None, trust_ok=None, tools_ok=None, python_ok=None, tokens_ok=None,
                  sandbox_ok=None, sandbox_error=None)
    deadline = time.monotonic() + timeout
    reachability_failed = False
    readiness_path = Path(state) / (name + '.json')
    soft_timeout = None

    def fail(check, reason):
        if check == 'startup-writability':
            record['startup_writability_error'] = clean(reason)
        elif check == 'served-legs':
            record['served_legs_error'] = clean(reason)
        elif check == 'writer_cores':
            record['writer_cores_error'] = clean(reason)
        else:
            record['failures'].append(clean(f'{check}: {reason}'))

    def command(check, script, steps=None, outputs=None, **plan):
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            fail(check, 'timeout')
            return None
        try:
            from .remote_ps import invocation, plan_body
            if config.get('local'):
                argv, body = ['pg-spawnd', 'steps'], plan_body(script, steps, **plan)
            else:
                remote, body = invocation(config, script, steps, **plan)
                argv = ['ssh', '-o', 'BatchMode=yes', '-o', 'ConnectTimeout=10',
                        '--', config['ssh'], remote]
            extra = {} if body is None else {'input': body.decode('utf-8')}
            reply = runner(argv, capture_output=True,
                           text=True, encoding="utf-8", errors="replace", timeout=remaining, **extra)
            if body is not None and outputs and reply.returncode in outputs:
                return outputs[reply.returncode] + '\n'  # A plan reports its branch as an exit code.
            if check == 'build-target' and reply.returncode:
                error = getattr(reply, 'stderr', '').rstrip('\n')
                fail(check, error if reply.returncode == 2 and error.startswith('disk_low:') else BUILD_PROBE_ERROR)
                return None
            if reply.returncode and not (check == 'doctor' and reply.returncode == 1):
                fail(check, 'command_failed')
                return None
            return reply.stdout
        except subprocess.TimeoutExpired:
            fail(check, 'timeout')
        except OSError:
            fail(check, 'command_failed')
        return None

    def command_argv(check, *words):
        """Run one argv: arguments with shell-special characters stay literal on every transport."""
        return command(check, shlex.join(words), [{'argv': list(words)}])

    def measure_argv(check, words, parse):
        return measure(check, shlex.join(words), parse, steps=[{'argv': list(words)}])

    def measure(check, script, parse, **plan):
        output = command(check, script, **plan)
        if output is not None:
            try:
                return parse(output)
            except (ValueError, TypeError, KeyError, IndexError, AttributeError):
                fail(check, BUILD_PROBE_ERROR if check == 'build-target' else 'invalid_response')
        return None

    try:
        if not config.get('local') and not config['ssh']:
            fail('reachable', 'no_route')
            reachability_failed = True
        elif command('reachable', 'true') is not None:
            record['reachable'] = True
            record['src_ok'] = check_sources(name, config, command, fail)
            if config.get('registry'):
                record['tools_ok'] = command(
                    'tools', 'command -v git && command -v python3 && command -v codex',
                    [{'argv': [tool, '--version']} for tool in ('git', 'python3', 'codex')]) is not None
                record['tokens_ok'] = command('tokens', 'codex login status') is not None
                readiness = measure_argv(
                    'trust', ['pg-host-readiness', '--project', config['repo'], '--json'], json.loads)
                if isinstance(readiness, dict):
                    record['sandbox_ok'] = readiness.get('sandbox_ok') is True
                    record['sandbox_error'] = clean(readiness.get('sandbox_error') or '') or None
                    record['trust_ok'] = readiness.get('errors') == []
                    if not record['trust_ok']:
                        fail('trust', 'readiness check failed')
                else:
                    record['trust_ok'] = False
                    if readiness is not None:
                        fail('trust', 'invalid_response')
            repo = shlex.quote(config['repo'])
            env_file = config.get('env_file')
            env_prefix = f'set -a && . {shlex.quote(env_file)} >/dev/null 2>&1 && ' if env_file else ''
            prefix = 'cd ' + shlex.quote(config['spawner_src']) + ' && ' + env_prefix
            if config.get('state_dir'):
                prefix += 'PLANGRAPH_SPAWN_STATE=' + shlex.quote(config['state_dir']) + ' '
            prefix += 'PYTHONPATH=src python3 -m plangraph.spawner.'
            def spawner(rest):
                """The step plan of `python3 -m plangraph.spawner.<rest>` run from the source dir."""
                name, *args = shlex.split(rest)
                env = {'PYTHONPATH': 'src'}
                if config.get('state_dir'):
                    env['PLANGRAPH_SPAWN_STATE'] = config['state_dir']
                plan = dict(cwd=config['spawner_src'], steps=[
                    {'argv': ['python3', '-m', 'plangraph.spawner.' + name, *args], 'env': env}])
                if config.get('env_file'):
                    plan['env_file'] = config['env_file']
                return plan
            if config.get('registry'):
                session = config.get('session_unit') or ''
                words = ['pg-spawnd', 'host', 'build-target']
                plan = {'env_file': config['env_file']} if config.get('env_file') else {}
                record['cargo_build'] = measure('build-target', shlex.join(words), placement_reply,
                                                steps=[{'argv': words}], **plan)
                words = ['pg-spawnd', 'host', 'startup-writability']
                if config.get('state_dir'):
                    words.extend(('--state', config['state_dir']))

                def startup_paths(output):
                    values = json.loads(output)
                    flags = {key: values[key] for key in ('run_root_ok', 'target_dir_ok')}
                    if any(type(value) is not bool for value in flags.values()):
                        raise ValueError()
                    return flags

                # A failed target selection stays failed in the startup probe.
                pin = json.dumps(record['cargo_build'])
                script = f'{env_prefix}{BUILD_PIN}={shlex.quote(pin)} {shlex.join(words)}'
                paths = measure('startup-writability', script, startup_paths,
                                steps=[{'argv': words, 'env': {BUILD_PIN: pin}}], **plan)
                if paths is not None:
                    record.update(paths)
                    for key, reason in (('run_root_ok', 'run_root_unwritable'),
                                        ('target_dir_ok', 'target_dir_unwritable')):
                        if not paths[key]:
                            record[key.replace('_ok', '_error')] = reason
                record['python_ok'] = python_test_tools(
                    measure, fail, prefix, config['repo'],
                    session if session.endswith('.service') else None, spawner)
            def memory_fields(output):
                available = re.search(r'^MemAvailable:\s+(\d+) kB$', output, re.M)
                total = re.search(r'^MemTotal:\s+(\d+) kB$', output, re.M)
                return int(available[1]) // 1024, int(total[1]) // 1024 if total else None
            memory = measure('memory', 'cat /proc/meminfo', memory_fields)
            if memory is not None:
                record['mem_available_mb'], record['mem_total_mb'] = memory
            record['writer_cores'] = measure_argv('writer_cores', ['nproc'], lambda s: int(s.strip()))
            record['disk_free_gb'] = measure_argv('disk', ['df', '-Pk', '--', config['repo']],
                lambda s: int(s.splitlines()[-1].split()[3]) // (1024 * 1024))
            for mount in config.get('work_mounts', []):
                if not isinstance(mount, str) or not mount.startswith('/') or mount == '/':
                    fail('disk', 'invalid work mount')
                    continue
                if command_argv('disk.mount', 'mountpoint', '-q', '--', mount) is None:
                    fail('disk', f'work mount unavailable: {mount}')
                    continue
                free = measure_argv('disk', ['df', '-Pk', '--', mount],
                    lambda s: int(s.splitlines()[-1].split()[3]) // (1024 * 1024))
                if free is not None:
                    record.setdefault('work_mounts', {})[mount] = free
                    if free < config.get('disk_floor_gb', 5):
                        fail('disk', f'disk_low: {mount}: free {free} GB')
            if config.get('work_drives'):
                def free_gb(s):
                    return int(s.splitlines()[-1].split()[3]) // (1024 * 1024)
                record['work_drives'] = [
                    dict(path=d['path'], disk_floor_gb=d.get('disk_floor_gb', config.get('disk_floor_gb', 5)),
                         disk_free_gb=measure_argv('disk', ['df', '-Pk', '--', d['path']], free_gb))
                    for d in config['work_drives']]
            def sha(s):
                value = s.strip()
                if not re.fullmatch(r'[0-9a-f]{40,64}', value):
                    raise ValueError()
                return value
            record['checkout_sha'] = measure_argv('checkout', ['git', '-C', config['repo'], 'rev-parse', 'HEAD'], sha)
            fetched = command_argv('fetch', 'git', '-C', config['repo'], 'fetch', 'origin', 'main')
            if fetched is not None:
                record['main_sha'] = measure_argv('main', ['git', '-C', config['repo'], 'rev-parse', 'origin/main'], sha)
                def count(s):
                    if not re.fullmatch(r'\d+', s.strip()):
                        raise ValueError()
                    return int(s.strip())
                record['behind_main'] = measure_argv('behind_main', ['git', '-C', config['repo'], 'rev-list', '--count', 'HEAD..origin/main'],
                    count)
                if record['behind_main']:
                    fail('behind_main', str(record['behind_main']) + ' behind')
            if record['checkout_sha'] and record['main_sha'] and record['checkout_sha'] != record['main_sha']:
                fail('checkout', 'behind')
            def parse_doctor(output):
                doctor = json.loads(output)
                ok, rows = doctor['ok'], doctor['checks']
                if not isinstance(ok, bool) or not isinstance(rows, list):
                    raise ValueError()
                for row in rows:
                    status = row['status']
                    if not isinstance(row['name'], str) or not isinstance(status, str):
                        raise ValueError()
                    try:
                        host_doctor.DoctorStatus(status)
                    except ValueError:
                        label = status if re.fullmatch(r'[a-z][a-z0-9_-]{0,31}', status) else 'unrecognized'
                        fail('doctor', f'unknown_status {label}')
                        return None
                return ok, rows
            def read_doctor():
                return measure('doctor', prefix + 'doctor --json', parse_doctor, **spawner('doctor --json'))

            doctor = read_doctor()
            timeout_detail = doctor_timeout(doctor) if doctor is not None else None
            if timeout_detail:
                doctor = read_doctor()
                if doctor is not None and doctor_timeout(doctor) == timeout_detail:
                    soft_timeout = timeout_detail
            if doctor is not None:
                ok, rows = doctor
                record['doctor_ok'] = ok and not any(r['status'] == 'fail' for r in rows)
                record['keeper_ok'] = any(r['name'] == 'keeper_whoami' and r['status'] == 'pass' for r in rows)
                for row in rows:
                    if row['status'] == 'fail':
                        label = row['name'] if re.fullmatch(r'[a-z_]+', row['name']) else 'check'
                        if soft_timeout is None:
                            fail('doctor.' + label, 'failed')
                if not record['doctor_ok'] and soft_timeout is None:
                    fail('doctor', 'failed')
                if not record['keeper_ok']:
                    fail('keeper', 'whoami_failed')
            if config.get('session_unit'):
                session = config['session_unit']
                probe = ('systemctl --user is-active --quiet -- ' if session.endswith((
                    '.service', '.scope', '.socket', '.target', '.timer', '.path', '.mount',
                    '.automount', '.swap', '.slice', '.device')) else
                    'plangraph wait-pid --check --pid-file ' if session.endswith('.pid') else 'pgrep -x -- ')
                record['spawner_session'] = command_argv('session', *shlex.split(probe), session) is not None
            elif not config.get('registry'):
                fail('session', 'not_configured')
            run_probe = 'remote_ps' if config.get('registry') else 'cli ps'
            def count_live_runs(output):
                runs = json.loads(output)['runs']
                if not isinstance(runs, list) or any(not isinstance(row['status'], str) for row in runs):
                    raise ValueError()
                return sum(row['status'] == 'running' for row in runs), live_native_writers(runs)
            counts = measure('runs', prefix + run_probe, count_live_runs, **spawner(run_probe))
            if counts is not None:
                record['live_runs'], record['live_native_writers'] = counts
            if config.get('sample_served_legs'):
                record.update(recent_served_legs(Path(state) / (name + '.json'), time.time()))
                if 'served_legs' not in record:
                    served = 'host_ready --served-legs'
                    rows = measure('served-legs', prefix + served, served_leg_rows, **spawner(served))
                    if rows is not None:
                        rows, checked = settle_served_legs(Path(state) / (name + '.json'), rows, time.time())
                        record.update(served_legs=rows, served_legs_checked_at=checked)
            if record['mem_available_mb'] is not None and record['mem_available_mb'] < config['floor_mb']:
                fail('memory', 'below_floor')
            drives = record.get('work_drives')
            if drives:
                # A host with work drives is ready while one drive meets its own floor.
                if not any(d['disk_free_gb'] is not None and d['disk_free_gb'] >= d['disk_floor_gb'] for d in drives):
                    fail('disk', f"disk_low: free {drives[0]['disk_free_gb']} GB")
            elif record['disk_free_gb'] is not None and record['disk_free_gb'] < config.get('disk_floor_gb', 5):
                fail('disk', f"disk_low: free {record['disk_free_gb']} GB")
        else:
            reachability_failed = True
    except (MemoryError, RecursionError):
        raise
    except Exception:
        # Ordinary host/probe errors must not hide any host's lines.
        fail('config', 'invalid_response_or_config')
    record['checked_at'] = datetime.now(timezone.utc).isoformat()
    if reachability_failed:
        fail('unreachable', 'other_checks_unknown')
    if soft_timeout:
        if not record['failures'] and recent_clean_readiness(readiness_path, name):
            record['soft_failures'] = [soft_timeout]
        else:
            record['failures'].append(soft_timeout)
    record['ok'] = not record['failures']
    try:
        persist(readiness_path, json.dumps(record))
    except (MemoryError, RecursionError):
        raise
    except Exception:
        # Persistence errors also leave a reportable failure, never abort the fan-out.
        fail('state', 'write_failed')
        record['ok'] = False
    return record


def _windows_available_memory_mb(*, total=False):
    """Read Windows physical memory in MiB, available by default."""
    import ctypes

    class MemoryStatus(ctypes.Structure):
        _fields_ = [('dwLength', ctypes.c_ulong), ('dwMemoryLoad', ctypes.c_ulong),
                    *((name, ctypes.c_ulonglong) for name in (
                        'ullTotalPhys', 'ullAvailPhys', 'ullTotalPageFile', 'ullAvailPageFile',
                        'ullTotalVirtual', 'ullAvailVirtual', 'ullAvailExtendedVirtual'))]
    status = MemoryStatus()
    status.dwLength = ctypes.sizeof(status)
    if not ctypes.windll.kernel32.GlobalMemoryStatusEx(ctypes.byref(status)):
        raise OSError('GlobalMemoryStatusEx failed')
    return (status.ullTotalPhys if total else status.ullAvailPhys) // (1024 * 1024)


def available_memory_mb():
    # Windows has no /proc: every local spawn died with ENOENT before launch (2026-11-09).
    if os.name == 'nt':
        return _windows_available_memory_mb()
    try:
        memory = next(int(line.split()[1]) // 1024 for line in Path('/proc/meminfo').read_text().splitlines()
                      if line.startswith('MemAvailable:'))
    except (StopIteration, IndexError) as exc:
        raise ValueError('MemAvailable missing') from exc
    return memory


ADMISSION_WAIT_ENV, ADMISSION_POLL_ENV = 'PLANGRAPH_ADMISSION_WAIT_S', 'PLANGRAPH_ADMISSION_POLL_S'

def _seconds(name, default):
    try:
        value = float(os.environ.get(name, default))
    except ValueError:
        return default
    return value if value >= 0 else default

def admission_window(default=120.0):
    """Seconds a spawn without room keeps re-checking admission before it is refused."""
    return _seconds(ADMISSION_WAIT_ENV, default)


def live_native_writers(runs):
    """Count open native writers owned by this host, including waits inside a run."""
    return sum(row.get('run_kind') == 'native-codex'
               and row.get('status') in ('running', 'waiting')
               and row.get('ended') is None
               and not row.get('origin_receipt') and not row.get('overflow_remote')
               for row in runs)

def admission_poll():
    """Seconds between re-checks (at most 60: a queued run is never left unchecked longer)."""
    return min(max(_seconds(ADMISSION_POLL_ENV, 15.0), 0.01), 60.0)


CACHEDIR_SIGNATURE = b'Signature: 8a477f597d28d172789f06886806bc55'


def prune_stale_private_targets(parent, prefix, age, now=None):
    cutoff = (time.time() if now is None else now) - age
    with suppress(OSError):
        for entry in parent.glob(prefix + '*'):
            with suppress(OSError):
                if entry.is_dir() and not entry.is_symlink() and entry.stat().st_mtime < cutoff:
                    shutil.rmtree(entry, ignore_errors=True)


def cargo_output(path):
    """True when ``path`` holds a regular CACHEDIR.TAG with Cargo's signature or a real .rustc_info.json."""
    tag, info = Path(path) / 'CACHEDIR.TAG', Path(path) / '.rustc_info.json'
    try:
        if tag.is_file() and not tag.is_symlink() and tag.read_bytes().startswith(CACHEDIR_SIGNATURE):
            return True
        if info.is_file() and not info.is_symlink() and info.stat().st_size <= 1 << 20:
            data = json.loads(info.read_text())
            return isinstance(data, dict) and 'rustc_fingerprint' in data
    except (OSError, ValueError, TypeError):
        pass
    return False


def live_runner(runner):
    """Default-equivalent runners use fresh code; injected transports stay local."""
    from .runner import SpawnerRunner
    from .proc_kill import oom_process_factory
    from .git_guard import CODE_TREE
    return (type(runner) is SpawnerRunner and runner.process_factory is oom_process_factory
            and bool(os.environ.get('PLANGRAPH_SPAWNER_REPO') or (CODE_TREE / '.git').exists()))


def resources(service):
    from .overflow import available_memory_mb
    return 0, available_memory_mb()


def cargo_artifact(output, name):
    """The named executable Cargo reports, and the human-readable rest."""
    executable, text = None, []
    for line in output.splitlines():
        try:
            message = json.loads(line) if line.startswith('{') else None
        except ValueError:
            message = None
        if message is None:
            text.append(line)
        elif message.get('reason') == 'compiler-message':
            text.append(message.get('message', {}).get('rendered', ''))
        elif (message.get('reason') == 'compiler-artifact' and message.get('executable')
              and message.get('target', {}).get('name') == name
              and 'bin' in message['target'].get('kind', [])):
            executable = message['executable']
    return executable, ''.join(line + '\n' for line in text if line)


def policy_artifact(output):
    return cargo_artifact(output, 'pg-policy')
