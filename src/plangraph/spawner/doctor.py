"""Host readiness: python3 -m plangraph.spawner.doctor [--json] [--probe] [--memory-probe].

Default checks never call a provider or deliver an event. --probe opts into
the existing liveness probes (up to three routed legs per role).
--memory-probe uses og-memory with OG_MEMORY_BASE_URL set to the plangraph
graph route and OG_MEMORY_TOKEN_FILE set to a private token file.
Any failed check makes the command exit 1; missing optional harnesses are skipped.
"""
from __future__ import annotations

import argparse
import asyncio
from enum import StrEnum
import json
import os
import re
from pathlib import Path
import stat
import subprocess
import sys
import urllib.request

from plangraph._loaded_identity import find_host_tool

TIMEOUT = 10
_watchdog_values = set()


class DoctorStatus(StrEnum):
    PASS = 'pass'
    WARN = 'warn'
    FAIL = 'fail'
    SKIP = 'skip'


def load_watchdog_env():
    """Load service defaults silently, without replacing shell overrides."""
    try:
        lines = (Path.home() / '.config/plangraph/watchdog.env').read_text().splitlines()
    except (OSError, UnicodeError):
        return
    for line in lines:
        line = line.strip()
        if not line or line.startswith('#') or '=' not in line:
            continue
        key, value = (part.strip() for part in line.split('=', 1))
        if len(value) >= 2 and value[0] == value[-1] and value[0] in "\"'":
            value = value[1:-1]
        if key and '\0' not in key and '\0' not in value and key not in os.environ:
            os.environ.setdefault(key, value)
            _watchdog_values.add(value)


def clean(value):
    from .env_redact import redact_output
    from .env_redact import redact_env_values
    text = redact_env_values(str(value), os.environ)
    # Also scrub unstructured subprocess/HTTP errors, including opaque tokens.
    for secret in sorted(_watchdog_values, key=len, reverse=True):
        if secret:
            text = re.sub(r'(?<![A-Za-z0-9_-])' + re.escape(secret)
                          + r'(?![A-Za-z0-9_-])', '[REDACTED]', text)
    try:
        secret = Path(os.environ['PG_TOKEN_FILE']).read_text().strip()
        if secret:
            text = text.replace(secret, '[REDACTED]')
    except (KeyError, OSError, UnicodeError):
        pass
    return ' '.join(redact_output(text).split())[:600]


async def mcp(module, command=None):
    child = await asyncio.create_subprocess_exec(
        *(command or [sys.executable, '-m', module]),
        stdin=asyncio.subprocess.PIPE, stdout=asyncio.subprocess.PIPE,
        stderr=asyncio.subprocess.DEVNULL)
    async def exchange():
        async def send(message):
            child.stdin.write((json.dumps(dict(jsonrpc='2.0', **message)) + '\n').encode())
            await child.stdin.drain()
        async def receive(identity):
            while True:
                line = await child.stdout.readline()
                if not line:
                    raise RuntimeError('MCP child exited before reply')
                reply = json.loads(line)
                if reply.get('id') == identity:
                    if 'error' in reply:
                        raise RuntimeError('MCP protocol error')
                    return reply['result']
        await send(dict(id=1, method='initialize', params=dict(
            protocolVersion='2024-11-05', capabilities={},
            clientInfo=dict(name='host-doctor', version='1'))))
        await receive(1)
        await send(dict(method='notifications/initialized'))
        await send(dict(id=2, method='tools/list', params={}))
        tools = (await receive(2)).get('tools', [])
        if not tools:
            raise ValueError('tools/list returned no tools')
        return DoctorStatus.PASS, f'{len(tools)} tools'
    try:
        return await asyncio.wait_for(exchange(), TIMEOUT)
    finally:
        if child.returncode is None:
            try:
                child.kill()
            except ProcessLookupError:
                pass
        await child.wait()


def whoami():
    from .notify import _NoRedirectHandler
    url, filename = os.environ.get('PG_URL'), os.environ.get('PG_TOKEN_FILE')
    if not url or not filename:
        raise ValueError('PG_URL and PG_TOKEN_FILE required')
    with open(filename) as stream:
        if os.name == 'posix' and stat.S_IMODE(os.fstat(stream.fileno()).st_mode) & ~0o600:
            raise PermissionError('token file mode wider than 0600')
        token = stream.read().strip()
    if not token:
        raise ValueError('empty token file')
    request = urllib.request.Request(url.rstrip('/') + '/v1/whoami',
                                     headers={'Authorization': 'Bearer ' + token})
    with urllib.request.build_opener(_NoRedirectHandler()).open(request, timeout=TIMEOUT) as response:
        if response.status != 200:
            raise ValueError(f'HTTP {response.status}')
        identity = json.load(response)
    return DoctorStatus.PASS, f"principal={identity['name']} role={identity['role']}"


def completion():
    from .notify import KeeperSink, KeeperNotConfigured
    sink = KeeperSink()
    if not sink.url or not sink.token_file:
        raise KeeperNotConfigured('completion requires PG_URL and PG_TOKEN_FILE')
    return DoctorStatus.PASS, 'keeper completion sink configured'


async def harness(name):
    binary, missing = find_host_tool(name)
    if binary is None:
        return DoctorStatus.SKIP, missing
    child = await asyncio.create_subprocess_exec(binary, '--version',
        stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.STDOUT)
    try:
        output, _ = await asyncio.wait_for(child.communicate(), TIMEOUT)
        if child.returncode:
            raise RuntimeError(f'version exited {child.returncode}')
        return DoctorStatus.PASS, (output.decode(errors='replace').splitlines() or [''])[0]
    finally:
        if child.returncode is None:
            try:
                child.kill()
            except ProcessLookupError:
                pass
        await child.wait()


def claude_shell(environ=None, settings_path=None, platform=None):
    """Whether Claude sessions on this host run their Bash tool with bash semantics.

    zsh breaks agent commands (unquoted $var is not word-split, an unmatched glob aborts the
    command, `=word` expands). The override is CLAUDE_CODE_SHELL, from the environment or the
    env block of the Claude settings file; without it sessions use the login shell.
    """
    environ = os.environ if environ is None else environ
    if (platform or sys.platform) == 'win32':
        return DoctorStatus.SKIP, 'shell override applies to POSIX hosts'
    value = environ.get('CLAUDE_CODE_SHELL')
    if not value:
        path = settings_path or Path(environ.get('CLAUDE_CONFIG_DIR')
                                     or Path.home() / '.claude') / 'settings.json'
        try:
            env_block = json.loads(Path(path).read_text()).get('env', {})
            value = env_block.get('CLAUDE_CODE_SHELL') if isinstance(env_block, dict) else None
        except (OSError, ValueError, AttributeError):
            value = None
    shell = value or environ.get('SHELL') or ''
    if Path(shell).name == 'bash':
        return DoctorStatus.PASS, 'sessions run ' + shell
    return DoctorStatus.FAIL, ('sessions run ' + (shell or 'the login shell') +
                    ' (zsh word-splitting, nomatch and = expansion break agent commands);'
                    ' set CLAUDE_CODE_SHELL=/bin/bash in the Claude settings env block')


def host_path(checks):
    from plangraph.fleet_sync.genconfig import config_dir
    try:
        registry = json.loads((config_dir() / 'hosts.json').read_text())
        name = (os.environ.get('PLANGRAPH_HOST_NAME') or registry['self']).casefold()
        hosts = registry['hosts']
        if not isinstance(hosts, list):
            raise ValueError('invalid hosts')
        matches = []
        for candidate in hosts:
            aliases = candidate.get('aliases', [])
            if not isinstance(aliases, list):
                raise ValueError('invalid aliases')
            if name in [s.casefold() for s in [candidate['id'], *aliases]]:
                matches.append(candidate)
        host = next(iter(matches))
        env = host.get('env', {})
        if not isinstance(env, dict):
            raise ValueError('invalid env')
        key = 'PATH'
        if host.get('os') == 'windows':
            key = next((key for key in env if key.casefold() == 'path'), 'PATH')
        if key not in env:
            return None
        path = env[key]
        if not isinstance(path, str) or not path or '\0' in path:
            raise ValueError('invalid PATH')
        return path
    except FileNotFoundError:
        return None  # The registry is optional; a present but broken one is not.
    except StopIteration:
        detail = 'host identity mismatch: no matching id or alias'
    except (OSError, ValueError, KeyError, TypeError, AttributeError):
        detail = 'invalid host registry'
    checks.append(dict(name='host_path', status=DoctorStatus.FAIL, detail=detail))
    return None


async def diagnose(probe=False, memory_probe=False):
    checks = []
    original = os.environ.get('PATH')
    path = host_path(checks)
    try:
        if path is not None:
            os.environ['PATH'] = path
        return await _diagnose(probe, checks, memory_probe)
    finally:
        if path is not None:
            if original is None:
                os.environ.pop('PATH', None)
            else:
                os.environ['PATH'] = original


def _memory_access():
    try:
        result = subprocess.run(['og-memory', 'probe-access'], check=False,
            stdin=subprocess.DEVNULL, capture_output=True, timeout=2 * TIMEOUT + 2)
    except FileNotFoundError:
        return DoctorStatus.FAIL, 'og-memory unavailable'
    except subprocess.TimeoutExpired:
        return DoctorStatus.FAIL, 'og-memory probe timed out'
    except OSError:
        return DoctorStatus.FAIL, 'og-memory probe unavailable'
    success = b'HealthOk AuthenticatedReadOk plangraph HTTP 0.13'
    if result.returncode == 0 and result.stdout.strip() == success and not result.stderr:
        return DoctorStatus.PASS, success.decode('ascii')
    reason = result.stderr.strip()
    if result.returncode == 1 and not result.stdout and reason in {
        b'HttpUnconfigured', b'HttpConfigurationUnavailable', b'HealthUnavailable',
        b'HealthTimeout', b'WrongGraph', b'MissingHub', b'Unauthorized', b'Forbidden',
        b'UnsupportedApi', b'ReadUnavailable', b'ReadTimeout',
    }:
        return DoctorStatus.FAIL, reason.decode('ascii')
    return DoctorStatus.FAIL, 'unexpected og-memory probe response'


async def _diagnose(probe, checks, memory_probe=False):
    from plangraph.planner.legs import HARNESSES
    from .service import SpawnService
    from .leg_probe import probe_many
    plans = {}
    def source_checks():
        from .remote_ps import configured_hosts, host_timeout, MAX_WORKERS
        env = dict(os.environ)
        try:
            hosts = configured_hosts()
        except (OSError, ValueError, KeyError, TypeError):
            hosts = []
        else:
            # The probe checks the same registry-resolved entries `ps` queries.
            if hosts:
                env['PLANGRAPH_PS_HOSTS_JSON'] = json.dumps({'hosts': hosts})
        probe_timeout = max([host_timeout(host) for host in hosts], default=0)
        timeout = max(TIMEOUT, ((len(hosts) + MAX_WORKERS - 1) // MAX_WORKERS) * probe_timeout + TIMEOUT)
        binary, missing = find_host_tool('pg-spawnd')
        if binary is None:
            detail = 'unavailable' if missing == 'not on PATH' else missing
            return [dict(name='ps_hosts', status=DoctorStatus.FAIL, detail=detail)]
        detail = 'host query failed'
        try:
            result = subprocess.run([binary, 'doctor-sources'], check=False,
                stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                stderr=subprocess.DEVNULL, timeout=timeout, env=env)
            rows = json.loads(result.stdout)
            if (result.returncode == 0 and isinstance(rows, list)
                    and all(isinstance(row, dict)
                            and all(isinstance(row.get(key), str)
                                    for key in ('name', 'status', 'detail'))
                            for row in rows)):
                return [{key: row[key] for key in ('name', 'status', 'detail')}
                        for row in rows]
        except FileNotFoundError:
            detail = 'unavailable'
        except (OSError, subprocess.TimeoutExpired, ValueError, UnicodeError):
            pass
        return [dict(name='ps_hosts', status=DoctorStatus.FAIL, detail=detail)]
    checks.extend(await asyncio.to_thread(source_checks))

    async def check(name, operation):
        try:
            result = operation()
            status, detail = await result if hasattr(result, '__await__') else result
        except Exception as exc:
            status, detail = DoctorStatus.FAIL, f'{type(exc).__name__}: {exc}'
        row = dict(name=name, status=status, detail=clean(detail))
        if name in ('mcp_spawner', 'mcp_keeper') and detail.startswith('TimeoutError:'):
            row['timeout_seconds'] = TIMEOUT
        checks.append(row)

    for component in ('spawner', 'keeper'):
        await check('mcp_' + component, lambda: mcp('plangraph.' + component + '.mcp'))
    await check('keeper_whoami', whoami)
    await check('completion_delivery', completion)
    await check('claude_shell', claude_shell)
    if memory_probe:
        await check('omnigraph_access', lambda: asyncio.to_thread(_memory_access))
    for name in HARNESSES:
        await check('harness_' + name, lambda: harness(name))
    harnesses = [find_host_tool(name) for name in HARNESSES]
    if not any(binary for binary, _ in harnesses):
        filtered = next((reason for _, reason in harnesses if reason != 'not on PATH'), None)
        detail = 'no harness found: ' + filtered if filtered else 'no harness on PATH'
        await check('harness_any', lambda: (DoctorStatus.FAIL, detail))

    service = None
    def route(role):
        nonlocal service
        if service is None:
            service = SpawnService()
        plan = service.route(dict(title='Host readiness', estimate_tokens=100,
                                  tier='STD'), role=role,
                             writer_families=('openai',) if role == 'review' else ())
        if not plan.legs:
            raise ValueError('no routed leg')
        plans[role] = [leg.id for leg in plan.legs[:3]]
        return DoctorStatus.PASS, plan.legs[0].id

    async def probe_role(role):
        if not probe:
            return DoctorStatus.SKIP, 'enable with --probe'
        if role not in plans:
            raise ValueError('no routed legs to probe')
        kwargs = {'role': role} if role == 'review' else {}
        result = await probe_many(service.runner, legs=plans[role], **kwargs)
        rows = result['probes']
        outcomes = {row['id']: row for row in rows}
        detail = '; '.join(leg + ': ' + ('answered' if outcomes.get(leg, {}).get('ok')
            else str(outcomes.get(leg, {}).get('reason', 'no probe result'))) for leg in plans[role])
        return (DoctorStatus.PASS if any(outcomes.get(leg, {}).get('ok') for leg in plans[role]) else DoctorStatus.FAIL), detail

    for role in ('implement', 'review'):
        await check('route_' + role, lambda: route(role))
        await check('probe_' + role, lambda: probe_role(role))
    return dict(checks=checks, ok=not any(row['status'] == DoctorStatus.FAIL for row in checks))


def main(argv=None):
    load_watchdog_env()
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--json', action='store_true')
    parser.add_argument('--probe', action='store_true')
    parser.add_argument('--memory-probe', action='store_true',
                        help='check Omnigraph health and the authenticated plangraph hub read')
    args = parser.parse_args(argv)
    result = asyncio.run(diagnose(args.probe, args.memory_probe))
    if args.json:
        print(json.dumps(result))
    else:
        for row in result['checks']:
            print(f"{row['name']}: {row['status']} {row['detail']}")
    return 0 if result['ok'] else 1


if __name__ == '__main__':
    sys.exit(main())
