"""RAM-based local admission and opt-in public-repository SSH placement."""
from __future__ import annotations

import argparse
import json
import logging
import os
from pathlib import Path
import re
import secrets
import shlex
import subprocess
import sys
import tempfile
import time
import uuid
from typing import NamedTuple

from plangraph.keeper.credential_guard import mask
from plangraph.fleet_sync.genconfig import REMOTE_PLACEMENT_CLOSED, config_dir, generate, remote_open
from plangraph.routing_errors import ParameterRefused, SpawnRefused

from .host_ready_source import available_memory_mb, _windows_available_memory_mb, live_native_writers
from .private_io import atomic_write_private
from .run_refusal import named_spawn_refusal, remote_refusal_fields


def reclaim_build_inventory(checkout):
    from .host_ready_source import BUILD_PIN, build_target, build_target_binary
    try:
        inventory = build_target(inventory=True)
        if inventory['shared'] or inventory['mounts']:
            env = dict(os.environ)
            env.pop(BUILD_PIN, None)
            reply = subprocess.run([build_target_binary(), 'host', 'post-run-cargo'],
                                   cwd=checkout, env=env, capture_output=True, text=True, encoding='utf-8', errors='replace', timeout=30)
            return not reply.returncode and json.loads(reply.stdout)['freed_bytes'] > 0
    except (OSError, RuntimeError, subprocess.SubprocessError, ValueError, KeyError):
        pass
    return False

def __getattr__(name):
    # Keep the compatibility attribute without loading the executable module on import.
    if name == 'cli':
        from importlib import import_module
        return import_module('.cli', __package__)
    raise AttributeError(name)


class Decision(NamedTuple):
    host: str | None
    reason: str


class RemoteRefusal(ValueError):
    """Safe remote failure reason with an optional masked admission receipt."""

    def __init__(self, reason, *, receipt=None):
        super().__init__(reason)
        self.receipt = receipt


def failure_reason(exc):
    """Describe the failure without exposing exception values or private paths."""
    if isinstance(exc, OSError):
        return 'remote spawn OS operation failed: ' + (os.strerror(exc.errno) if exc.errno else 'I/O error')
    if isinstance(exc, KeyError):
        return 'remote spawn configuration missing a required field'
    if isinstance(exc, TypeError):
        return 'remote spawn input has an invalid type'
    return 'remote spawn input or receipt has an invalid value'


def registry_caps():
    """Read the same registry location and JSON format as fleet-sync."""
    try:
        registry = json.loads((config_dir() / 'hosts.json').read_text())
        if not isinstance(registry['hosts'], list):
            raise ValueError('hosts must be a list')
        return registry
    except (OSError, ValueError, KeyError, TypeError):
        logging.warning('hosts registry missing or malformed; overflow disabled, local RAM defaults 3000/2048 MB')
        return {'hosts': [], 'self': None}


def placement_config(registry, role=None):
    """Derive placement routes from the authoritative registry.

    A check role is placed like implement (it runs the same host commands and builds),
    so it uses that role's eligible hosts and resource ramp."""
    try:
        config = generate(registry)['overflow-hosts.json']
        config['registry'] = True
        if role is not None:
            placement_role = 'implement' if role == 'check' else role
            config['hosts'] = {name: host for name, host in config['hosts'].items()
                               if placement_role in host.get('roles', [placement_role])}
        return config
    except (OSError, ValueError, KeyError, TypeError, AttributeError):
        logging.warning('invalid hosts registry routes; overflow disabled')
        return {'hosts': {}, 'public_repos': []}


def host_config(registry, name):
    for host in registry.get('hosts', []):
        if not isinstance(host, dict):
            continue
        aliases = host.get('aliases')
        names = [host.get('id'), *(aliases if isinstance(aliases, list) else [])]
        if not isinstance(name, str) or not any(
                isinstance(alias, str) and alias.lower() == name.lower() for alias in names):
            continue
        return host
    return {}


NO_WRITER_PLACE = 'no_writer_place'


class WriterPlaceUnavailable(SpawnRefused):
    """The target lost its last place between placement and registration."""


def native_writer_profile(registry, name):
    """Read writer places from the host's profile in the trusted product checkout."""
    row = host_config(registry, name)
    key = row.get('id') or name
    if not isinstance(key, str) or not re.fullmatch(r'[a-z][a-z0-9-]{0,31}', key):
        return row
    local = host_config(registry, registry.get('self'))
    repo = local.get('repos', {}).get('plangraph', {}).get('root')
    root = Path(repo).expanduser() if repo else Path(__file__).resolve().parents[3]
    path = root / 'configuration' / 'hosts' / (key + '.toml')
    return live_native_writers(dict(path=str(path), profile=row), 'profile')


def local_writer_hardware():
    """Sample the local CPU count and total host memory in MiB."""
    try:
        cores = len(os.sched_getaffinity(0)) if hasattr(os, 'sched_getaffinity') else os.cpu_count()
        if os.name == 'nt':
            return cores, _windows_available_memory_mb(total=True)
        total = re.search(r'^MemTotal:\s+(\d+) kB$', Path('/proc/meminfo').read_text(), re.M)
        return cores, int(total[1]) // 1024 if total else None
    except OSError:
        return None, None


def writer_places(profile, cores=None, total_mb=None):
    """Use the host's explicit limit first, then hardware for worker hosts."""
    if 'writer_places' in profile:
        value = profile['writer_places']
        return max(0, value) if type(value) is int else 0
    if profile.get('orchestration_only') is True:
        return 0
    if type(cores) is not int or type(total_mb) is not int:
        return None
    return live_native_writers(dict(cores=cores, total_mb=total_mb), 'writer-places')


def local_writer_places(profile):
    """Read hardware only when the profile leaves the limit to the host formula."""
    configured = writer_places(profile)
    return configured if configured is not None else (writer_places(profile, *local_writer_hardware()) or 0)


def placement_policy(registry, config):
    name = os.environ.get('PLANGRAPH_HOST_NAME') or registry.get('self')
    host = host_config(registry, name)
    name = host.get('id') or name
    hosts = config.get('hosts', {})
    local = hosts.get(name, {}) if isinstance(hosts, dict) else {}
    return name, (host.get('orchestration_only') is True or
                  isinstance(local, dict) and local.get('orchestration_only') is True)


#: Roles whose work must run on a worker when one is connected; an orchestrator
#: whose registry lists none of them takes one only after every worker refuses.
DEVELOPMENT_ROLES = frozenset({'implement', 'review', 'research', 'judge', 'check'})


def local_development_refused(registry, role='implement'):
    """Whether this host orchestrates: it lists no development role or has no run capacity.

    The controller registry can carry ``roles: []`` and zero caps so it
    orchestrates rather than developing. It is still a valid last resort. A
    worker that lists any development role keeps its local-first admission.
    """
    if role not in DEVELOPMENT_ROLES:
        return False
    name = os.environ.get('PLANGRAPH_HOST_NAME') or registry.get('self')
    host = host_config(registry, name)
    if not host:
        return False
    roles = host.get('roles')
    if isinstance(roles, list) and not DEVELOPMENT_ROLES.intersection(roles):
        return True
    caps = host.get('caps')
    return isinstance(caps, dict) and caps.get('max_runs') == 0


def host_caps(registry, name, role='implement'):
    role = 'implement' if role == 'check' else role
    host = host_config(registry, name)
    if host:
        caps = host.get('caps')
        warmup = host.get('warmup')
        ramp = warmup.get('ramp_mb') if isinstance(warmup, dict) else None
        if (isinstance(caps, dict) and type(caps.get('mem_floor_mb')) is int
                and caps['mem_floor_mb'] >= 0 and isinstance(ramp, dict) and ramp
                and all(type(value) is int and value > 0 for value in ramp.values())):
            return ramp.get(role, max(ramp.values())), caps['mem_floor_mb']
    logging.warning('host %r: missing or malformed registry caps; not an overflow target', name)
    return None


def local_limits(registry, role='implement'):
    caps = host_caps(registry, os.environ.get('PLANGRAPH_HOST_NAME') or registry.get('self'), role)
    if caps is None:
        logging.warning('local admission using conservative RAM defaults: floor 3000 MB, role 2048 MB')
    return caps or (2048, 3000)


def memory_refusal(free_mb, reservation_mb, floor_mb):
    """Worker-core mem_fit: effective_free_mb - reservation_mb >= mem_floor_mb.

    These callers supply MemAvailable without unmaterialized slot reservations.
    The independent OOM guard remains in force.
    """
    if free_mb - reservation_mb >= floor_mb:
        return None
    return f'memory: free {free_mb} MB, floor {floor_mb} MB, role {reservation_mb} MB'


def memory_floor_record(memory, role_mb, floor, detail, role='implement'):
    return dict(run_id='run-' + uuid.uuid4().hex, status='refused', role=role,
                reason='host_memory_floor', overflow_reason=detail, exit_code=2,
                mem_available_mb=memory, floor_mb=floor, role_mb=role_mb, ended=time.time(),
                error=f'host_memory_floor: MemAvailable {memory} MB, floor {floor} MB, role {role_mb} MB; {detail}')


def _disk_refusal(row):
    drives = row.get('work_drives')
    if drives is not None:
        if not isinstance(drives, list) or not drives:
            return 'malformed readiness'
        low = []
        for d in drives:
            if not isinstance(d, dict):
                return 'malformed readiness'
            free, floor = d.get('disk_free_gb'), d.get('disk_floor_gb', row.get('disk_floor_gb', 5))
            if any(type(v) not in (int, float) or not 0 <= v < float('inf') for v in (free, floor)):
                return 'malformed readiness'
            if free >= floor:
                return None
            low.append(free)
        return f'disk_low: free {low[0]} GB'
    if row.get('disk_free_gb') is not None and any(
            type(value) not in (int, float) or not 0 <= value < float('inf')
            for value in (row['disk_free_gb'], row.get('disk_floor_gb', 5))):
        return 'malformed readiness'
    if row.get('disk_free_gb') is not None and row['disk_free_gb'] < row.get('disk_floor_gb', 5):
        return f"disk_low: free {row['disk_free_gb']} GB"
    return None


def decide(local_mem_mb, role_mb, floor_mb, ready_records, public, *,
            remote_first=False, local_refusal=None, host_order=(),
            compare_local=False, local_fallback=False, last_resort=False, remote_required=False, leg=None):
    """Select from config-enriched readiness records; age is computed on read.

    ``last_resort`` records why an orchestrator is running a development role
    itself: the decision names every connected host's refusal.
    """
    local_reason = local_refusal or memory_refusal(local_mem_mb, role_mb, floor_mb)
    if not local_reason and not remote_first and not compare_local:
        return Decision(None, 'local room')
    if not public:
        if not local_reason or remote_first:
            return Decision(None, local_reason or 'local_fallback_no_remote')
        return Decision(None, local_reason + '; queue: repo is not public (absent or unknown allowlist)')
    candidates, refused = [], []
    records = ready_records.items() if remote_first else sorted(ready_records.items())
    for index, (name, row) in enumerate(records):
        reason = row.get('refusal') or readiness_leg_refusal(row, leg)
        if not reason:
            if not row.get('ssh'):
                reason = 'no_route'
            elif row.get('ok') is not True:
                reason = 'failed readiness'
            elif row.get('fresh') is not True:
                reason = 'stale readiness'
            elif (disk_reason := _disk_refusal(row)):
                reason = disk_reason
            elif any(type(row.get(key)) is not int or row[key] < 0
                     for key in ('live_runs', 'mem_available_mb')):
                reason = 'malformed readiness'
            elif any(type(row.get(key)) is not int or row[key] < minimum
                     for key, minimum in (('role_mb', 1), ('floor_mb', 0))):
                reason = 'missing or malformed registry caps'
            else:
                reason = memory_refusal(row['mem_available_mb'], row['role_mb'], row['floor_mb'])
        if reason:
            refused.append(f'{name}: {reason}')
        else:
            if remote_first:
                index = host_order.index(name) if name in host_order else len(host_order)
            candidates.append((row.get('placement_fallback') is True,
                               -(row['mem_available_mb'] - row['floor_mb']), index, name))
    if compare_local and not local_reason:
        candidates.append((local_fallback, -(local_mem_mb - floor_mb), -1, None))
    if candidates:
        fallback, neg_headroom, _, name = min(candidates)
        if compare_local:
            return Decision(name, f"{'fallback: ' if fallback else ''}{-neg_headroom} MB above memory floor")
        return Decision(name, 'remote_most_free_ram' if remote_first else local_reason)
    if remote_required:
        named = '; '.join(refused) or 'no overflow hosts configured'
        return Decision(None, f'{local_reason or "no_ready_host"}; refused: {named}')
    if remote_first:
        if not last_resort:
            return Decision(None, local_reason or 'local_fallback_no_remote')
        named = '; '.join(refused) or 'no overflow hosts configured'
        return Decision(None, (local_reason + '; ' if local_reason else '') +
                        'local_fallback_no_remote; refused: ' + named)
    return Decision(None, local_reason + '; queue: ' + ('; '.join(refused) or 'no overflow hosts configured'))


def readiness_dir():
    return Path.home() / '.local/state/plangraph/host-ready'


def read_readiness(name):
    from .host_ready import fresh
    if Path(name).name != name or name in ('.', '..'):
        raise ValueError('invalid host name')
    data = json.loads((readiness_dir() / (name + '.json')).read_text())
    if data['host'] != name:
        raise ValueError('host mismatch')
    return {**data, 'fresh': fresh(dict(data, ok=True))}


def readiness_leg_refusal(record, leg):
    """Use a fresh explicit refusal for the exact leg, including its probe's reason."""
    from .host_ready_source import SERVED_LEGS_INTERVAL
    checked = record.get('served_legs_checked_at')
    rows = record.get('served_legs')
    if not isinstance(leg, str) or type(checked) not in (int, float) or not isinstance(rows, dict):
        return None
    sample = rows.get(leg)
    if (0 <= time.time() - checked < SERVED_LEGS_INTERVAL
            and isinstance(sample, dict) and sample.get('served') is False):
        return f"leg_not_served: {leg} ({sample.get('reason') or 'unknown'})"
    return None


def local_unserved_models():
    """Build local route exclusions from exact legs the readiness sweep found unusable."""
    from plangraph.planner.legs import leg_active, spawnable_legs
    name = os.environ.get('PLANGRAPH_HOST_NAME') or os.environ.get('PLANGRAPH_HOST')
    if not name:
        return {}
    try:
        record = read_readiness(name)
    except (OSError, ValueError, KeyError, TypeError):
        return {}
    by_model = {}
    for leg in spawnable_legs():
        if leg.harness == 'opencode' and leg_active(leg):
            by_model.setdefault(leg.model, []).append(readiness_leg_refusal(record, leg.id))
    return {model: reasons[0] for model, reasons in by_model.items() if all(reasons)}


def worker_host_refusal(name, state=None):
    """Consume the phase published by Rust at the placement origin."""
    if not name:
        return None
    state = Path(state or os.environ.get('PLANGRAPH_SPAWN_STATE') or
                 Path(os.environ.get('XDG_STATE_HOME') or Path.home() / '.local/state') / 'plangraph')
    try:
        if Path(name).name != name or name in ('.', '..'):
            raise ValueError('invalid host name')
        phase = json.loads((state / 'worker-hosts' / (name + '.json')).read_text())['phase']
        if phase == 'ready':
            return None
        if phase in ('unreachable', 'rejoining'):
            return 'worker host ' + phase
    except FileNotFoundError:
        return None
    except (OSError, ValueError, KeyError, TypeError):
        pass
    return 'worker host state unavailable'


def apply_worker_refusals(records, state):
    for name, row in records.items():
        if refusal := worker_host_refusal(name, state):
            row['refusal'] = refusal
    return records


SANDBOX_UNAVAILABLE = 'sandbox_unavailable:'


def sandbox_refusal(row):
    if row.get('sandbox_ok') is True:
        return None
    error = row.get('sandbox_error')
    if isinstance(error, str) and error.startswith(SANDBOX_UNAVAILABLE):
        return error
    detail = error if isinstance(error, str) and error else 'workspace-write sandbox has no successful probe'
    return f'{SANDBOX_UNAVAILABLE} {detail}; operator action: review the bwrap AppArmor profile or user namespace sysctl'


def startup_refusal(row, needs_cargo):
    if row.get('fresh') is True:
        if row.get('run_root_ok') is False:
            return 'run_root_unwritable'
        if needs_cargo and row.get('target_dir_ok') is False:
            return 'target_dir_unwritable'
    return None


def ready_records(config, role='implement'):
    records = {}
    registry = registry_caps()
    for name, host in config.get('hosts', {}).items():
        row = {}
        try:
            row = dict(host)
            data = read_readiness(name)
            row.update({key: data.get(key) for key in ('ok', 'live_runs', 'mem_available_mb', 'disk_free_gb', 'fresh',
                                                     'sandbox_ok', 'sandbox_error', 'run_root_ok', 'target_dir_ok',
                                                     'served_legs', 'served_legs_checked_at', 'live_native_writers',
                                                     'writer_cores', 'mem_total_mb')})
            if data.get('work_drives') is not None:
                row['work_drives'] = data['work_drives']
        except (OSError, ValueError, KeyError, TypeError, AttributeError):
            row['refusal'] = 'missing or malformed readiness'
        if config.get('registry') and row.get('remote_placement') is not True:
            row.setdefault('refusal', REMOTE_PLACEMENT_CLOSED)  # the host's switch is off
        caps = host_caps(registry, name, role)
        if caps is None:
            row.setdefault('refusal', 'missing or malformed registry caps')
        else:
            row.update(role_mb=caps[0], floor_mb=caps[1])
        records[name] = row
    return records


def local_resources(state=None):
    from . import cli
    runs = cli.SpawnService(state=state).ps()['runs']
    return sum(row.get('status') == 'running' for row in runs), available_memory_mb()


def swap_used_pct():
    try:
        values = {line.split(':')[0]: int(line.split()[1])
                  for line in Path('/proc/meminfo').read_text().splitlines()
                  if line.startswith(('SwapTotal:', 'SwapFree:'))}
        total, free = values['SwapTotal'], values['SwapFree']
    except (KeyError, IndexError, ValueError) as exc:
        raise ValueError('swap readings missing or malformed') from exc
    if not 0 <= free <= total:
        raise ValueError('invalid swap readings')
    return 100 * (total - free) / total if total else 0


def local_health_refusal(config, memory):
    if memory < config.get('local_min_available_mb', 4096):
        return 'local_min_available_mb'
    try:
        swap = swap_used_pct()
    except (OSError, ValueError):
        return 'local_swap_unavailable'
    if swap > config.get('local_max_swap_used_pct', 90):
        return 'local_max_swap_used_pct'
    return None


def repository_identity(path):
    """The repository a checkout belongs to, shared by every worktree of it.

    A linked worktree (at any depth) records the same Git common directory as the
    registered checkout, so its path is not its repository identity. A path that
    is not inside Git keeps its resolved path, so a plain fixture directory still
    compares as itself.
    """
    from .prompt_input import checkout_env
    path = Path(path).expanduser()
    try:
        found = subprocess.run(
            ['git', '-C', os.fspath(path), 'rev-parse', '--path-format=absolute', '--git-common-dir'],
            capture_output=True, text=True, encoding='utf-8', errors='replace',
            timeout=10, env=checkout_env())
        if found.returncode == 0 and found.stdout.strip():
            common = Path(found.stdout.strip())
            if not common.is_absolute():
                common = path / common
            return os.path.normcase(os.path.realpath(common))
    except (OSError, ValueError, subprocess.SubprocessError):
        pass
    try:
        return os.path.normcase(os.path.realpath(path.resolve()))
    except OSError:
        return os.path.normcase(str(path))


def repos_public(config, repo, diff=None):
    """Every repository contributing checkout or diff context must be public."""
    if diff is not None and not diff.get('repo'):
        raise ParameterRefused('diff_ref requires repo')
    allowed = {repository_identity(p) for p in config.get('public_repos', [])}
    return all(repository_identity(p) in allowed
               for p in [repo, *([diff.get('repo')] if diff is not None else [])])


def repo_interpreter(registry, path):
    """The interpreter the host registry records for the repository at `path`.

    `repos.<id>.python` in the hosts config the spawner already loads; a check role
    never assumes a `.venv`. Returns None when no entry matches that root.
    """
    if not path:
        return None
    target = Path(path).expanduser().resolve()
    hosts = registry.get('hosts') if isinstance(registry, dict) else None
    rows = hosts.values() if isinstance(hosts, dict) else hosts or ()
    for host in rows:
        repos = host.get('repos') if isinstance(host, dict) else None
        entries = repos.values() if isinstance(repos, dict) else repos if isinstance(repos, list) else ()
        for repo in entries:
            if not isinstance(repo, dict) or not isinstance(repo.get('python'), str):
                continue
            root = repo.get('root') or repo.get('path')
            if isinstance(root, str) and Path(root).expanduser().resolve() == target:
                return repo['python']
    return None


def target_checkout(host, card):
    """Map only registered public repository identities to the target checkout."""
    source = (card.get('diff_ref') or {}).get('repo') or card.get('repo')
    other = card.get('repo')
    if source is not None and other is not None and repository_identity(source) != repository_identity(other):
        raise RemoteRefusal('checkout and diff name different repositories')
    if source is None or not host.get('registry'):
        return host['repo']
    identity = repository_identity(source)
    for name, root in host['public_repo_ids'].items():
        if identity == repository_identity(root) and name in host['repos']:
            return host['repos'][name]
    raise RemoteRefusal('public repository checkout unavailable on target')


def _git_output(repo, *args, timeout=30):
    from .prompt_input import checkout_env
    result = subprocess.run(['git', '-C', os.fspath(repo), *args], capture_output=True, text=True,
                            encoding='utf-8', errors='replace', env=checkout_env(), timeout=timeout)
    return result.stdout.strip() if result.returncode == 0 else None


#: Worker branch namespace for a placed commit; a native writer bases only on refs/heads/ or refs/tags/.
PLACEMENT_BRANCHES = 'refs/heads/plangraph-placement/'


def card_commit(repo, card):
    """The commit a run started from the named checkout begins at: ``base_ref``, else HEAD."""
    if not isinstance(repo, str) or not Path(repo).is_absolute() or not Path(repo).is_dir():
        return None
    ref = card.get('base_ref')
    revision = ref + '^{commit}' if isinstance(ref, str) and ref else 'HEAD^{commit}'
    return _git_output(repo, 'rev-parse', '--verify', '--end-of-options', revision)


def clean_checkout_head(repo):
    """Pin the current commit only when the checkout has no edits to leave behind."""
    from plangraph.routing_errors import SpawnRefused
    try:
        head = card_commit(str(repo), {})
        status = _git_output(repo, '-c', 'core.fsmonitor=false', 'status', '--porcelain',
                             '--untracked-files=all', '--ignore-submodules=none')
    except (OSError, subprocess.SubprocessError):
        head, status = None, None
    if not head or status is None:
        raise SpawnRefused('cannot verify the explicit cwd for placement')
    if status:
        raise SpawnRefused('explicit cwd is dirty: commit the changes or use a native-codex card')
    return head


def _origin_serves(repo, ref, sha, excludes):
    """Whether a worker can take branch ``ref`` from origin: origin's same branch contains ``sha``.

    The native writer pins a pushed ref over the local one, so such a base stays
    as the card names it; a stale local ``main`` thus never replaces origin's.
    A tag is never proven to be on origin, so it is placed by commit.
    """
    if not isinstance(ref, str) or not ref.startswith('refs/heads/'):
        return False
    tracking = 'refs/remotes/origin/' + ref.removeprefix('refs/heads/')
    if tracking not in excludes:
        return False
    return _git_output(repo, 'merge-base', '--is-ancestor', sha, tracking) is not None


def stage_checkout_commits(repo, sha, directory, excludes):
    """Bundle the commits of ``sha`` that no origin ref contains, or None if there are none.

    The worker's registered checkout has origin's history; only the lane's
    local commits and their objects travel. Git bundles a named ref, so the
    exact commit is pinned under a private ref while the bundle is written and
    the ref is removed afterwards. ``prerequisites`` are the origin commits the
    bundle builds on.
    """
    from .prompt_input import _MAX_REVIEW_BUNDLE, checkout_env
    not_origin = ['--not', *excludes] if excludes else []
    listed = _git_output(repo, 'rev-list', '--boundary', sha, *not_origin)
    if listed is None:
        raise ValueError('could not read the checkout commits')
    rows = listed.splitlines()
    if not any(row and not row.startswith('-') for row in rows):
        return None
    bundle_ref = 'refs/plangraph/placement/' + uuid.uuid4().hex
    git = lambda *args: subprocess.run(['git', '-C', os.fspath(repo), *args], capture_output=True,
                                      text=True, encoding='utf-8', errors='replace',
                                      env=checkout_env(), timeout=60)
    if git('update-ref', bundle_ref, sha).returncode:
        raise ValueError('could not pin the checkout commit')
    try:
        bundle = directory / 'placement.bundle'
        created = git('bundle', 'create', os.fspath(bundle), bundle_ref, *not_origin)
    finally:
        git('update-ref', '-d', bundle_ref)
    if created.returncode or not bundle.is_file():
        raise ValueError('could not bundle the checkout commits')
    if bundle.stat().st_size > _MAX_REVIEW_BUNDLE:
        raise ValueError('checkout bundle exceeds transfer limit')
    return dict(path=bundle, ref=bundle_ref, prerequisites=[row[1:] for row in rows if row.startswith('-')])


def native_placement(repo, card, directory):
    """What a native writer's base needs on a worker: None when origin serves it.

    Otherwise ``sha`` is the base commit, ``staged`` its bundle (None when origin
    already has the commit) and ``ref`` the worker branch the card's
    ``base_ref`` is rewritten to.
    """
    sha = card_commit(repo, card)
    if not sha:
        return None
    refs = _git_output(repo, 'for-each-ref', '--format=%(refname)', 'refs/remotes/origin')
    if refs is None:
        raise ValueError('could not read the origin refs')
    excludes = [ref for ref in refs.splitlines() if ref]
    if _origin_serves(repo, card.get('base_ref'), sha, excludes):
        return None
    return dict(sha=sha, staged=stage_checkout_commits(repo, sha, directory, excludes),
                ref=PLACEMENT_BRANCHES + secrets.token_hex(16))


def stage_review_diff(diff, directory):
    """Pin the exact commits in a disposable clone for review without a push."""
    from .prompt_input import checkout_env, _MAX_REVIEW_BUNDLE
    def git(repo, *args):
        return subprocess.run(['git', '-C', repo, *args], capture_output=True, check=True,
                              text=True, encoding='utf-8', errors='replace',
                              env=checkout_env(), timeout=30).stdout.strip()
    source = diff['repo']
    clone = str(directory / 'review.git')
    git(source, 'clone', '-q', '--shared', '--bare', '--', source, clone)
    for key in ('base', 'head'):
        diff[key] = git(source, 'rev-parse', '--verify', '--end-of-options', diff[key] + '^{commit}')
        git(clone, 'update-ref', 'refs/review/' + key, diff[key])
    boundary = git(source, 'merge-base', diff['head'], 'refs/remotes/origin/main')
    if boundary == diff['head']:
        return []
    bundle = directory / 'review.bundle'
    git(clone, 'bundle', 'create', str(bundle), 'refs/review/base', 'refs/review/head', '^' + boundary)
    if bundle.stat().st_size > _MAX_REVIEW_BUNDLE:
        raise ValueError('review bundle exceeds transfer limit')
    return [bundle]


def remote_spawn(name, host, card, prompt, options, *, automatic=False, checkout_head=None):
    """Use private staging, quote every remote argument, never echo SSH stderr."""
    from plangraph.planner.route_policy import refuse_card_sandbox
    refuse_card_sandbox(card)   # a wider card never leaves this host
    options = list(options)
    if 'cwd' in card or any(v == '--cwd' or v.startswith('--cwd=') for v in options):
        raise RemoteRefusal('explicit cwd cannot overflow to another checkout')
    from .remote_ps import invocation
    from .prompt_input import placement_transfer_steps, review_bundle_input, review_transfer_steps
    if not automatic and (refusal := named_spawn_refusal(name)) is not None:
        raise RemoteRefusal(refusal)
    alias = host['ssh']
    checkout = target_checkout(host, card)
    def ssh(command, *, binary=False, steps=None, plan=None, **kwargs):
        """Run a script on the host's login shell, or a step plan where no shell exists (WSL)."""
        encoding = {} if binary else {'text': True, 'encoding': 'utf-8', 'errors': 'replace'}
        remote, body = invocation(host, command, steps, **(plan or {}))
        if body is not None:
            kwargs['input'] = body if binary else body.decode('utf-8')
        return subprocess.run(['ssh', '-o', 'BatchMode=yes', '-o', 'ConnectTimeout=5',
                               '--', alias, remote], capture_output=True,
                              timeout=165, **encoding, **kwargs)
    try:
        staging = ssh('mktemp -d')
    except (OSError, subprocess.SubprocessError):
        raise RemoteRefusal('remote staging failed') from None
    if staging.returncode:
        raise RemoteRefusal('remote staging failed')
    directory = staging.stdout.strip()
    if not directory.startswith('/') or '\n' in directory:
        raise RemoteRefusal('remote staging path invalid')
    q = shlex.quote
    bundle_files, bundle_proof = [], None
    placement, start_sha = None, None
    try:
        with tempfile.TemporaryDirectory() as local:
            rewritten = json.loads(json.dumps(card))
            rewritten.pop('cargo_build', None)
            source_repo = (card.get('diff_ref') or {}).get('repo') or card.get('repo')
            if checkout_head or rewritten.get('run_kind') == 'native-codex':
                rewritten['repo'] = checkout
            diff = rewritten.get('diff_ref')
            declared = 'review_bundle' in rewritten
            bundle = rewritten.pop('review_bundle', None)
            if declared and (not diff or not host.get('registry')):
                raise RemoteRefusal('declared review bundle needs registered worker placement')
            if diff:
                from plangraph.planner.seats import _check_diff_ref
                _check_diff_ref(diff)
                if host.get('registry'):
                    try:
                        if declared:
                            bundle_files, bundle_proof = review_bundle_input(diff, Path(local), bundle, prompt)
                        else:
                            bundle_files = stage_review_diff(diff, Path(local))
                    except (OSError, ValueError, subprocess.SubprocessError):
                        raise RemoteRefusal('could not verify review bundle and prompt' if declared else
                                            'could not prepare exact review commits') from None
                diff['repo'] = checkout
            elif checkout_head or rewritten.get('run_kind') == 'native-codex':
                try:
                    placement = native_placement(
                        source_repo, dict(base_ref=checkout_head) if checkout_head else rewritten, Path(local))
                    placement = placement or (json.loads(subprocess.run(['plangraph', 'overflow-fallback-placement', checkout_head, PLACEMENT_BRANCHES], capture_output=True, check=True, timeout=10).stdout) if checkout_head and host.get('registry') else None)
                except (OSError, ValueError, subprocess.SubprocessError):
                    raise RemoteRefusal('could not prepare the checkout commits') from None
                if placement:
                    rewritten['base_ref'] = placement['ref']
                if checkout_head:
                    # A continuation must still begin from the supplied checkout's pinned HEAD.
                    rewritten.pop('continuation', None)
                    if '--run-worktree' not in options:
                        options.append('--run-worktree')
            elif '--run-worktree' not in options:
                # Such a run starts from the worker checkout as it is.
                start_sha = card_commit(source_repo, rewritten)
            atomic_write_private(Path(local) / 'card.json', json.dumps(rewritten))
            atomic_write_private(Path(local) / 'prompt.txt', prompt)
            files = [Path(local) / 'card.json', Path(local) / 'prompt.txt', *bundle_files,
                     *([placement['staged']['path']] if placement and placement['staged'] else [])]
            if host.get('wsl_distro'):
                for path in files:
                    target = directory + '/' + path.name
                    copied = ssh('', binary=True, steps=[{
                        'write_file': {'path': target, 'mode': 0o600},
                        'stdin_hex': path.read_bytes().hex()}])
                    if copied.returncode:
                        raise RemoteRefusal('remote copy failed')
            else:
                copied = subprocess.run(['scp', '--', *map(str, files), alias + ':' + q(directory + '/')],
                                        capture_output=True, text=True, encoding='utf-8', errors='replace',
                                        timeout=60)
                if copied.returncode:
                    raise RemoteRefusal('remote copy failed')
        commands = []
        if host.get('env_file'):
            commands.append('set -a && . ' + q(host['env_file']) + ' && set +a')
        commands.append('cd ' + q(checkout))
        if diff:
            prepare, prepare_steps = review_transfer_steps(
                checkout, directory, diff, bool(bundle_files), bundle_proof)
            if ssh(' && '.join(prepare), steps=prepare_steps, plan={'cwd': checkout}).returncode:
                raise RemoteRefusal('remote checkout cannot resolve the reviewed commits')
        if placement:
            prepare, prepare_steps = placement_transfer_steps(
                checkout, directory, placement['sha'], placement['ref'], placement['staged'])
            if ssh(' && '.join(prepare), steps=prepare_steps, plan={'cwd': checkout}).returncode:
                raise RemoteRefusal('remote checkout cannot receive the card commit')
        if placement or start_sha:
            pinned = placement['ref'] if placement else 'HEAD'
            verify = ['git', 'rev-parse', '--verify', '--end-of-options', pinned + '^{commit}']
            checked = ssh('cd ' + q(checkout) + ' && ' + shlex.join(verify),
                          steps=[{'argv': verify}], plan={'cwd': checkout})
            if checked.returncode or checked.stdout.strip() != (placement or {}).get('sha', start_sha):
                raise RemoteRefusal('remote HEAD does not match the card commit')
        command = ['python3', '-m', 'plangraph.spawner.cli']
        if host.get('state_dir'):
            command.extend(['--state', host['state_dir']])
        command.extend(['spawn', '--card',
                   '@' + directory + '/card.json', '--prompt-file', directory + '/prompt.txt'])
        spawn = shlex.join(command + options)
        nonce = secrets.token_hex(16)
        begin, end = (f'PLANGRAPH_RECEIPT_{nonce}_{suffix}' for suffix in ('BEGIN', 'END'))
        commands.append("printf '%s\\n' " + q(begin))
        env = dict(PLANGRAPH_HOST_NAME=name, PLANGRAPH_HOST=name,
                   PLANGRAPH_PLACED_HOST=name, PYTHONPATH=host['spawner_src'],
                   PLANGRAPH_PLACEMENT_REASON=host.get('placement_reason') or 'registry placement')
        if checkout_head:
            env['PLANGRAPH_PLACED_BASE'] = subprocess.run([os.environ.get('PLANGRAPH_BIN') or __import__('shutil').which('plangraph') or 'pg-spawnd', 'overflow-placed-base', checkout_head], input=json.dumps((placement or {}).get('ref')), capture_output=True, text=True, encoding='utf-8', errors='replace', check=True, timeout=10).stdout.strip()
        if bundle_proof:
            env['PLANGRAPH_REVIEW_BUNDLE_INPUT'] = json.dumps(dict(
                bundle_proof, directory=directory, repo=checkout,
                base=diff['base'], head=diff['head']))
        assignments = ' '.join(f'{key}={q(value)}' for key, value in env.items())
        commands.append('{ ' + assignments + ' ' + spawn
                        + "; rc=$?; printf '\n%s\n' " + q(end) + ' ; exit "$rc"; }')
        spawn_plan = dict(cwd=checkout)
        if host.get('env_file'):
            spawn_plan['env_file'] = host['env_file']
        spawn_steps = [{'argv': command + options, 'env': env, 'receipt': {'begin': begin, 'end': end}}]
        try:
            result = ssh(' && '.join(commands), steps=spawn_steps, plan=spawn_plan)
        except (OSError, subprocess.SubprocessError):
            return {'run_id': 'run-' + uuid.uuid4().hex, 'status': 'unknown',
                    'host': name, 'acknowledged_unknown': True, 'reason': 'remote_launch_uncertain'}
        # Mask before parsing/exposing any remote output, including JSON keys.
        # Never retry an acknowledged spawn merely because its receipt is unreadable.
        output, _ = mask(result.stdout)
        lines = output.splitlines()
        if lines.count(begin) != 1 or lines.count(end) != 1 or lines.index(begin) >= lines.index(end):
            return {'run_id': 'run-' + uuid.uuid4().hex, 'status': 'unknown',
                    'host': name, 'acknowledged_unknown': True,
                    'reason': 'receipt_unbracketed'}
        try:
            receipt = json.loads('\n'.join(lines[lines.index(begin) + 1:lines.index(end)]))
        except ValueError:
            receipt = None
        if isinstance(receipt, dict) and receipt.get('status') == 'refused':
            reason, retained = remote_refusal_fields(
                receipt, card.get('run_kind') == 'native-codex', SANDBOX_UNAVAILABLE)
            raise RemoteRefusal(reason, receipt=retained)
        if '--seats' in options and isinstance(receipt, dict) and 'seat_group' in receipt:
            from .seat_artifact import remote_group_receipt
            try:
                return remote_group_receipt(receipt, name, (diff or {}).get('head'))
            except (TypeError, ValueError, KeyError):
                return dict(run_id='run-' + uuid.uuid4().hex, status='unknown',
                            host=name, acknowledged_unknown=True, reason='remote_review_group_unverified')
        if (isinstance(receipt, dict) and isinstance(receipt.get('run_id'), str)
                and receipt['run_id'].strip()):
            if checkout_head:
                from .remote_ps import placed_checkout_receipt
                receipt = placed_checkout_receipt(dict(receipt, placed_checkout=checkout), host)
            if bundle_proof and receipt.get('head_sha') == diff['head']:
                receipt['review_input'] = dict(bundle_proof, base=diff['base'], head=diff['head'])
            return receipt
        return {'run_id': 'run-' + uuid.uuid4().hex, 'status': 'unknown',
                'host': name, 'acknowledged_unknown': True}
    except subprocess.SubprocessError:
        raise RemoteRefusal('remote preparation failed before launch') from None
    finally:
        try:
            staged = [directory + '/' + name for name in
                      ('card.json', 'prompt.txt', 'review.bundle', 'placement.bundle')]
            ssh('rm -f -- ' + ' '.join(q(path) for path in staged) + '; rmdir -- ' + q(directory),
                steps=[{'argv': ['rm', '-f', '--', *staged]}, {'argv': ['rmdir', '--', directory]}],
                plan={'keep_going': True})
        except (OSError, subprocess.SubprocessError):
            logging.warning('remote staging cleanup could not be confirmed')


def native_repo(card):
    repo = card.get('repo')
    if not isinstance(repo, str) or not repo.strip() or not Path(repo).is_absolute():
        raise ValueError('native-codex requires an absolute card.repo')
    return Path(repo).resolve()


def lane_admit(service, card, prompt):
    """Admit the launch against this host's run records; return the card to register.

    The one door of the lane guard: every native launch that runs here (MCP, CLI, a forwarded
    target) and every local queueing passes it, and it alone sets the admitted-keys mark that
    the supervisor publishes. Launch options that no host state decides are refused first."""
    from plangraph.fleet_snapshot import _projection_binary
    from plangraph.routing_errors import SpawnRefused
    done = subprocess.run([_projection_binary(), 'lane-admit', '--state', str(service.state)],
                          input=json.dumps(dict(prompt=prompt, card=card)).encode(),
                          capture_output=True, timeout=60)
    if done.returncode:
        raise SpawnRefused(done.stderr.decode(errors='replace').strip() or 'lane admission failed')
    return json.loads(done.stdout)


def native_launch_checks(card, options):
    """The launch options of a native writer that no host state decides; returns (repo, effort).

    Shared by the launch boundary and the queue, so a request that cannot launch is refused
    on its options before any run record is read."""
    from plangraph.routing_errors import SpawnRefused
    from plangraph.planner.routing import rule_level
    if options.get('role', 'implement') != 'implement' or options.get('cwd'):
        raise ValueError('native-codex requires implement role and a host-relative card.repo')
    if options.get('dry_run'):
        raise ValueError('native-codex dry-run is not supported')
    repo = native_repo(card)
    try:
        return repo, rule_level(card)
    except (TypeError, ValueError) as exc:
        raise SpawnRefused(str(exc)) from exc


def native_queue_card(service, card, options):
    """The card of a native launch that waits for room: its options checked, its keys admitted."""
    native_launch_checks(card, options)
    return lane_admit(service, card, options.get('prompt', ''))


async def native_spawn(self, card, options):
    """Placement is already admitted; Rust owns the native writer lifecycle."""
    from plangraph.planner.route_policy import refuse_card_sandbox
    refuse_card_sandbox(card)   # before the binary lookup and the sandbox probe
    import asyncio, time
    from plangraph.fleet_snapshot import _projection_binary
    from .private_io import atomic_write_private
    import socket
    from plangraph.routing_errors import SpawnRefused
    repo, effort = native_launch_checks(card, options)
    binary = _projection_binary()
    card = await asyncio.to_thread(lane_admit, self, card, options.get('prompt', ''))
    from .host_ready import CARGO_BUILD, cargo_child_env, harness_path, refill_writer_host
    from .probe_cleanup import acquire_cargo_lease
    tool_env = dict(os.environ)
    tool_env['PATH'] = harness_path(tool_env, native_writer=True)
    # Resolve on the placed host before creating a run or acknowledging admission.
    probe = await asyncio.create_subprocess_exec(binary, 'native-tools', '--check-sandbox',
        stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.PIPE, env=tool_env)
    tools, error = await probe.communicate()
    if probe.returncode:
        raise SpawnRefused(error.decode(errors='replace').strip())
    tool_environment = json.loads(tools)
    placement = options.get('_placement')
    host = (placement or {}).get('host') or os.environ.get('PLANGRAPH_HOST_NAME') or socket.gethostname()
    if placement:
        placement = dict(placement, host=host)
    reason = sandbox_refusal(tool_environment)
    if reason:
        return self.save_refusal(SpawnRefused(reason), card=card, placement=placement,
                                 host=host, reason=reason, run_kind='native-codex')
    record = dict(run_id='run-' + uuid.uuid4().hex, run_kind='native-codex',
        host=host, status='running', started=time.time(), role='implement', writer_family='openai',
        base_ref=card.get('base_ref'), repo=str(repo),
        plan=dict(effort=effort, p_source='override'))
    record.update(tool_environment)
    from .exit_outcome import native_harness_fields, native_launch_failure
    record.update(native_harness_fields(record['host']))
    if placement:
        record['placement'] = placement
    from .item_key import annotate_item
    from .notify import KeeperSink, annotate_native
    annotate_item(record, card)
    annotate_native(record, card)
    keeper = KeeperSink()
    if keeper.url and keeper.token_file:
        try:
            parent = await asyncio.to_thread(keeper.identity)
            if isinstance(parent.get('name'), str) and parent['name']:
                record['keeper_parent_principal'] = parent['name']
        except (OSError, ValueError, AttributeError):
            pass  # A legacy launch can run; typed scope changes require a verified parent.
    record_path = self._path(record['run_id'])
    directory = record_path.parent
    from .notify import inbox_lock
    registry = registry_caps()
    _, controller = placement_policy(registry, placement_config(registry, 'implement'))
    profile = native_writer_profile(registry, host)
    if controller:
        profile = dict(profile, orchestration_only=True)
    places = local_writer_places(profile)
    # The target's run records are authoritative. Readiness is only a placement hint.
    with inbox_lock(self.state / 'native-writer-admission'):
        active, places = live_native_writers(dict(profile=profile, card=card, places=places, state=str(self.state)), 'capacity')
        if active >= places:
            raise WriterPlaceUnavailable(f'{NO_WRITER_PLACE}: {active}/{places} places occupied')
        record.update(live_native_writers(dict(profile=profile, card=card, places=places), 'record'))
        request = dict(record=record, card=card, prompt=options.get('prompt', ''), record_path=str(record_path))
        if cargo_build := CARGO_BUILD.get():
            request['cargo_build'] = cargo_build
        atomic_write_private(directory / 'native-request.json', json.dumps(request))
        self._save(record)
    # The lease admits the launch only (refused while a reclaim holds it); the native writer
    # takes it again around each writer turn and cargo check, so an idle run never blocks a trim.
    lease = None
    try:
        env = cargo_child_env(os.environ)
        lease = await acquire_cargo_lease(env['CARGO_TARGET_DIR'])
        process = await asyncio.create_subprocess_exec(binary, 'native-writer',
            str(directory / 'native-request.json'), stdout=asyncio.subprocess.DEVNULL,
            stderr=asyncio.subprocess.PIPE, start_new_session=True,
            env=env)
    except (OSError, RuntimeError) as exc:
        native_launch_failure(record, exc)
        self._save(record)
        return record
    finally:
        if lease: lease.close()
    from .proc_kill import root_identity
    identity = root_identity(process.pid)
    async def finish():
        try:
            _, error = await process.communicate()
            import fcntl
            with (directory / 'writer-supervisor.lock').open('ab') as lock:
                try:
                    fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
                except BlockingIOError:
                    return
                final = self.result(record['run_id'])
                if final.get('resume_number'):
                    return
                if final.get('status') == 'running':
                    final.update(status='failed', exit_code=process.returncode or 6,
                                 reason=error.decode(errors='replace')[-4096:], ended=time.time())
                final.setdefault('ended', time.time())
                self._save(final)
            if final['status'] == 'completed':
                await asyncio.to_thread(refill_writer_host)
        except asyncio.CancelledError:
            survivors = await self.runner.kill_recorded(process.pid, identity)
            await process.wait()
            record.update(self.result(record['run_id']))
            record.update(status='failed' if survivors else 'cancelled', exit_code=130, ended=time.time())
            if survivors: record.update(reason='kill_incomplete', survivors=survivors)
            self._save(record)
            raise
    self.tasks[record['run_id']] = asyncio.create_task(finish())
    if options.get('wait_seconds') is None:
        await self.tasks[record['run_id']]
    elif options.get('wait_seconds', 0) > 0:
        await asyncio.wait([self.tasks[record['run_id']]], timeout=options['wait_seconds'])
    return self.result(record['run_id'])


def main(argv=None):
    from . import cli
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('verb', choices=['spawn'])
    parser.add_argument('--repo', required=True)
    parser.add_argument('--card', required=True)
    parser.add_argument('--prompt', required=True)
    parser.add_argument('--role', default='implement')
    parser.add_argument('--cwd')
    parser.add_argument('--state', help='invoking spawn state directory (local only; defaults to the service state)')
    args, options = parser.parse_known_args(argv)
    local = [*(['--state', args.state] if args.state is not None else []),
             'spawn', '--card', '@' + args.card]
    if args.cwd is not None:
        options.extend(['--cwd', args.cwd])
    if args.role != 'implement':
        options.extend(['--role', args.role])
    from plangraph.planner.route_policy import refuse_card_sandbox
    from plangraph.routing_errors import SpawnRefused
    try:
        refuse_card_sandbox(json.loads(Path(args.card).read_text()))
    except SpawnRefused as exc:
        # Before any resource, host or placement read; saved like every other refusal.
        cli.SpawnService(state=args.state).save_refusal(exc, args.role)
        print(exc, file=sys.stderr)
        return 2
    except (OSError, ValueError):
        pass  # Local CLI owns malformed input diagnostics.
    try:
        registry = registry_caps()
        config = placement_config(registry, args.role)
        if placement_policy(registry, config)[1] or (config.get('registry') and args.role == 'review'):
            return cli.main([*local, Path(args.prompt).read_text(), *options])
        role_mb, floor_mb = local_limits(registry, args.role)
        _, memory = local_resources(args.state) if args.state is not None else local_resources()
        from .host_ready import local_disk_admission
        try:
            card = json.loads(Path(args.card).read_text())
        except (OSError, ValueError):
            card = None  # Local CLI owns malformed input diagnostics.
        if (card or {}).get('run_kind') == 'native-codex':
            return cli.main([*local, Path(args.prompt).read_text(), *options])
        from .prompt_input import resolve_cwd
        cwd = resolve_cwd(args.cwd, card)
        named = cwd or ((card or {}).get('diff_ref') or {}).get('repo') or (card or {}).get('repo')
        local_host, _ = placement_policy(registry, config)
        disk = worker_host_refusal(local_host, args.state)
        selected = None
        if not disk:
            selected, disk = local_disk_admission(named or args.repo, cli.SpawnService(state=args.state),
                                                  args.role, movable=not named)
        if decide(memory, role_mb, floor_mb, {}, False, local_refusal=disk).reason == 'local room':
            placement = ['--cwd', selected] if selected is not None else []
            return cli.main([*local, Path(args.prompt).read_text(), *options, *placement])
        if card is None:
            card = json.loads(Path(args.card).read_text())
        repo = Path(cwd or args.repo).resolve()
        diff = card.get('diff_ref')
        public = repos_public(config, repo, diff)
        if not cwd and diff and Path(diff.get('repo')).resolve() != repo:
            public = False
        prompt = Path(args.prompt).read_text()
        from .host_ready import NO_BUILD_ROLES
        records = apply_worker_refusals(ready_records(config, args.role), args.state)
        needs_cargo = args.role not in NO_BUILD_ROLES
        for row in records.values():
            if refusal := startup_refusal(row, needs_cargo):
                row.setdefault('refusal', refusal)
        attempts = 0
        while True:
            decision = decide(memory, role_mb, floor_mb, records, public, local_refusal=disk)
            if decision.host is None or attempts == 2:
                detail = decision.reason if decision.host is None else 'refused: retry limit'
                detail = detail.replace('; queue:', '; refused:')
                refusals = [f'{name}: {row["refusal"]}' for name, row in sorted(records.items())
                            if row.get('refusal')]
                reported = detail.replace('; refused: ', '; ').removeprefix('refused: ').split('; ')
                detail = '; '.join([detail, *(reason for reason in refusals if reason not in reported)])
                record = memory_floor_record(memory, role_mb, floor_mb, detail, args.role)
                if not memory_refusal(memory, role_mb, floor_mb):
                    record.update(reason=detail, error=detail)
                cli.SpawnService(state=args.state)._save(record)
                print(json.dumps(record))
                print(record['error'], file=sys.stderr)
                return 2
            name = decision.host
            attempts += 1
            try:
                if refusal := worker_host_refusal(name, args.state):
                    raise RemoteRefusal(refusal)
                result = remote_spawn(name, config['hosts'][name], card, prompt, options, automatic=True)
                refusal = 'remote spawn failed'
            except RemoteRefusal as exc:
                result, refusal = None, str(exc)
            except (OSError, ValueError, KeyError, TypeError) as exc:
                result, refusal = None, failure_reason(exc)
            if result is not None:
                result.update(host=name, overflow_reason=decision.reason)
                print(mask(json.dumps(result))[0])
                return 0
            records[name]['refusal'] = refusal
    except (OSError, ValueError, KeyError, TypeError, AttributeError):
        print('overflow input or resource check failed', file=sys.stderr)
        return 1


if __name__ == '__main__':
    raise SystemExit(main())
