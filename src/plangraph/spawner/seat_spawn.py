"""Seat runs for :class:`~plangraph.spawner.service.SpawnService` (split from service.py, D-3198).

``spawn(seats=True)`` routes once and starts one review run per seat ``route`` picked;
an inline-only seat leg gets the card's diff inlined in its prompt.
"""
from __future__ import annotations

import asyncio
from dataclasses import asdict, replace
import inspect
import json
import os
import time
import uuid
from pathlib import Path

from plangraph.routing_errors import SpawnRefused

from .host_ready_source import (
    ADMISSION_WAIT_ENV, ADMISSION_POLL_ENV, admission_window, admission_poll,
    CARGO_BUILD, BUILD_PIN, build_target, capture_cargo_admission, live_runner, resources,
)
from .run_refusal import keep_lane, placement_refusal, retain_target_refusal
from .seat_artifact import (finish_smart_group, launch_seat_slots, publish_seat_group, refresh_seat_group,
                            seat_reasons, sync_seat, weak_pair_after_smart)

async def fresh_spawn(service, options, *, admission_passed=False):
    """Hand off to a durable Popen supervisor; detach once the admission reply arrives.

    The child skips admission, so the caller must state that admission passed.
    """
    if admission_passed is not True:
        raise RuntimeError('fresh_spawn_requires_parent_admission')
    import signal, subprocess, sys
    from contextlib import ExitStack
    from . import cli
    from .cli import _drain_chunks, _prune_supervisor_logs, _rotation_source
    from plangraph.routing_support import background_process_options
    state = service.state.resolve()
    context = ExitStack()
    acquiring = asyncio.create_task(asyncio.to_thread(context.enter_context, service.code_tree(state)))
    tree, child, task, handshaking = None, None, None, None
    release = context.close
    try:
        try:
            tree = await asyncio.shield(acquiring)
        except asyncio.CancelledError:
            while not acquiring.done():
                try: await asyncio.wait([acquiring])
                except asyncio.CancelledError: pass
            raise
        src = str(Path(tree['tree_path']) / 'src')
        env = dict(os.environ, PYTHONPATH=os.pathsep.join(filter(None, [src, os.environ.get('PYTHONPATH')])),
                   PYTHONDONTWRITEBYTECODE='1')
        if pin := CARGO_BUILD.get():
            env[BUILD_PIN] = json.dumps(pin)
        state.mkdir(parents=True, exist_ok=True)
        _prune_supervisor_logs(state)
        log = state / ('supervisor-' + uuid.uuid4().hex + '.stderr.log')
        bootstrap = '''import io, json, logging, os, pathlib, sys, threading, traceback
from plangraph.spawner import cli as supervisor
''' + _rotation_source() + '''payload = json.loads(sys.stdin.readline())
tree, admitted, cwd = payload.pop('_tree'), payload.pop('_admitted', False), payload.pop('_cwd')
sys.stdin = io.StringIO(json.dumps(payload) + '\\n')
path = sys.argv[1]
pathlib.Path(path + '.pid').write_text(str(os.getpid()))
if sys.platform.startswith('linux'):
    from plangraph.spawner.proc_kill import _stat
    tree['supervisor_pid_start'] = (_stat(os.getpid()) or (None,) * 5)[4]
tree['supervisor_stderr_path'] = path
tree['supervisor_pid'] = os.getpid()
read_fd, write_fd = os.pipe()
os.dup2(write_fd, 2)
os.close(write_fd)
handler = _private_rotating_log(path)
def drain():
    try:
        supervisor._drain_chunks(iter(lambda: os.read(read_fd, 8192), b''), lambda data:
            handler.emit(logging.makeLogRecord(dict(msg=data[-(1024 * 1024 - 16):].decode('utf-8', errors='replace'), args=()))))
    finally:
        handler.close(); os.close(read_fd)
thread = threading.Thread(target=drain, daemon=True); thread.start()
factory = supervisor.SpawnService
def service_with_tree(*args, **kwargs):
    service = factory(*args, **kwargs)
    service.fresh_tree = False
    service._parent_admitted = admitted
    service.runner.default_cwd = cwd
    save = service._save
    def save_tree(record):
        record.pop('tree_absent', None)
        record.update(tree)
        return save(record)
    service._save = save_tree
    return service
supervisor.SpawnService = service_with_tree
try:
    code = supervisor.main(['--supervise'])
except Exception:
    traceback.print_exc()
    code = 1
finally:
    sys.stderr.flush()
    os.close(2)
    thread.join(timeout=5)
raise SystemExit(code)
'''
        payload = {k: v for k, v in options.items() if k != 'wait_seconds'}
        payload.update(state=str(state), _tree=tree, _admitted=True,
                       _cwd=getattr(service.runner, 'default_cwd', None) or os.getcwd())
        with os.fdopen(os.open(log, os.O_WRONLY | os.O_CREAT | os.O_APPEND, 0o600), 'ab') as errors:
            child = cli._start_supervisor(cli.scope_argv([sys.executable, '-c', bootstrap, str(log)]),
                cwd=tree['tree_path'], env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                stderr=errors, **background_process_options(new_session=True, platform=os.name))
        def handshake():
            child.stdin.write((json.dumps(payload) + '\n').encode()); child.stdin.close()
            return child.stdout.readline()
        from .base_fresh import ADMISSION_TIMEOUT, spawn_runs
        handshaking = asyncio.ensure_future(asyncio.to_thread(handshake))
        line = await asyncio.wait_for(asyncio.shield(handshaking), ADMISSION_TIMEOUT + 5)
        if not line:
            tail = []
            _drain_chunks([log.read_bytes()], tail.append)
            raise ValueError('run_tree_worker_failed\n' + b''.join(tail).decode('utf-8', errors='replace')[-4096:])
        result = json.loads(line)
        async def finish():
            try:
                while child.poll() is None:
                    await asyncio.sleep(.05)
            finally:
                release()
        task = asyncio.create_task(finish())
        task.add_done_callback(lambda done: release())
        for record in spawn_runs(result):
            if 'run_id' in record:
                service.tasks[record['run_id']] = task
        if (wait := options.get('wait_seconds', 0)) is None:
            await asyncio.shield(task)
        elif wait > 0:
            try:
                await asyncio.wait_for(asyncio.shield(task), wait)
            except asyncio.TimeoutError:
                pass
        refresh_seat_group(service, result)
        for record in spawn_runs(result):
            if 'run_id' in record: record.update(service.result(record['run_id']))
        return result
    except BaseException:
        try:
            if task is None and child is not None:
                if child.poll() is None:
                    try: os.killpg(child.pid, signal.SIGKILL)
                    except (AttributeError, OSError): child.kill()
                await asyncio.to_thread(child.wait)
            if task is not None:
                task.cancel()
                await asyncio.gather(task, return_exceptions=True)
        finally:
            release()
        raise
    finally:
        if child is not None:
            if handshaking is not None:
                # The group is dead or detached; the pipe ends unblock the thread before the close.
                if child.poll() is not None or not handshaking.done():
                    try: child.stdin.close()
                    except OSError: pass
                try: await asyncio.wait_for(asyncio.shield(handshaking), 5)
                except BaseException: pass
            child.stdout.close()

_sleep = time.sleep   # test seam

def _open_queue(service, role, decision, window, host=None, card=None, options=None, placement=None):
    """The queued record of a spawn waiting for room, owned by this process; a native launch is checked and its keys admitted first."""
    if (card or {}).get('run_kind') == 'native-codex':
        from .overflow import native_queue_card; card = native_queue_card(service, card, options or {})
    from .proc_kill import _stat
    now = time.time()
    record = {'run_id': 'run-' + uuid.uuid4().hex, 'status': 'queued', 'role': role or 'implement',
              'reason': decision.reason, 'overflow_reason': decision.reason, 'started': now,
              'queued_until': now + window, 'owner_pid': os.getpid(),
              'owner_pid_start': (_stat(os.getpid()) or (None,) * 5)[4]}
    if host:
        record['host'] = host
    if placement is not None:
        record['placement'] = placement
    from .item_key import annotate_card_identity, annotate_item
    from .notify import annotate_native
    annotate_item(record, card)
    annotate_card_identity(record, card)
    annotate_native(record, card)
    from .overflow import NO_WRITER_PLACE
    if decision.reason == NO_WRITER_PLACE:
        from .notify import inbox_lock
        from .stall_watchdog import read_runs
        with inbox_lock(service.state / 'native-writer-queue'):
            record['queue_position'] = 1 + sum(
                row.get('status') == 'queued' and row.get('reason') == NO_WRITER_PLACE
                and not row.get('origin_receipt')
                for row in read_runs(service.state))
            service._save(record)
        if report := getattr(service, '_report_writer_queue', None):
            report(record)
    else:
        service._save(record)
    return record

def _queue_status(service, queued):
    try:
        return service.result(queued['run_id']).get('status')
    except (OSError, ValueError):
        return 'queued'

def _close_queue(service, queued, **fields):
    """End the wait: a run that found room leaves no record behind, any other end is saved.

    A run someone else ended meanwhile (cancel) keeps its saved record, which is returned."""
    if _queue_status(service, queued) != 'queued':
        return service.result(queued['run_id'])
    if fields.get('status') is None:
        import shutil
        shutil.rmtree(service._path(queued['run_id']).parent, ignore_errors=True)
        return None
    record = dict(queued, ended=time.time(), **fields)
    for key in ('owner_pid', 'owner_pid_start', 'queued_until'):
        record.pop(key, None)
    service._save(record)
    return record

def admit_writer_batch(card, options):
    """Run the shared Rust policy for an explicit writer batch before placement."""
    if not card or ('item_keys' not in card and 'batch_reason' not in card):
        return
    import subprocess
    command = ['plangraph', 'batch', 'admit']
    if repo := options.get('cwd') or card.get('cwd') or card.get('repo'):
        command.extend(['--repo', str(repo)])
    try:
        result = subprocess.run(command, input=json.dumps(card), capture_output=True,
                                text=True, encoding='utf-8', errors='replace', timeout=60)
    except (OSError, subprocess.SubprocessError) as error:
        raise SpawnRefused('batch_size: batch admission unavailable') from error
    if result.returncode:
        raise SpawnRefused(result.stderr.strip() or 'batch_size: batch admission failed')


def admit(service, options, *, card=None, preview=False):
    """Find an eligible host, including the selected leg's measured readiness."""
    """Enforce disk and RAM admission even without overflow configuration."""
    from plangraph.planner.route_policy import refuse_card_sandbox
    from .prompt_input import review_source_cwd, workspace_review
    refuse_card_sandbox(card)   # before the dry-run preview, placement or forwarding
    role = options.get('role', 'implement')
    selected_leg = options.get('leg') or getattr(getattr(options.get('_plan'), 'first_leg', None), 'id', None)
    review_workspace = workspace_review(card, role)
    declared_bundle = isinstance(card, dict) and 'review_bundle' in card
    if declared_bundle and not review_workspace:
        raise SpawnRefused('declared review bundle needs a repository review workspace')
    if options.get('dry_run'):
        if not preview and review_workspace:
            options['_placement'] = admit(service, dict(options, dry_run=False), card=card, preview=True) or {}
        return None
    if role == 'implement':
        admit_writer_batch(card, options)
    from . import overflow
    from .item_key import native_writer_review
    from .remote_ps import native_receipt
    registry = overflow.registry_caps()
    native = (card or {}).get('run_kind') == 'native-codex'
    config = overflow.placement_config(registry, None if native else role)
    local, orchestration_only = overflow.placement_policy(registry, config)
    development_last_resort = overflow.local_development_refused(registry, role)
    remote_first = orchestration_only or development_last_resort
    state = getattr(service, 'state', None)
    local_host = overflow.host_config(registry, local)
    places = overflow.live_native_writers(dict(profile=(local_writer_profile := dict(overflow.native_writer_profile(registry, local), orchestration_only=orchestration_only)), card=card, places=overflow.local_writer_places(local_writer_profile)), 'limit') if native else None
    remote_required = native and orchestration_only and places == 0
    placed = bool(local) and os.environ.get('PLANGRAPH_PLACED_HOST') == local
    local_repository_review = (role == 'review' and (card or {}).get('repository_review_required') is True
                               and not review_workspace)
    cwd = options.get('cwd') or (card or {}).get('cwd')
    explicit_cwd = cwd is not None or 'cwd' in (card or {})
    placed_cwd = (cwd and role == 'implement' and not (native or placed)
                  and config.get('registry') and config.get('public_repo_ids')
                  and not (card or {}).get('diff_ref')
                  and overflow.repos_public(config, cwd)
                  and (not (card or {}).get('repo')
                       or overflow.repository_identity(card['repo']) == overflow.repository_identity(cwd)))
    pinned_cwd = explicit_cwd and not (placed_cwd or
        config.get('registry') and review_source_cwd(card, role, options.get('cwd')))
    compare_local = (config.get('registry') and not development_last_resort
                     and not (placed or pinned_cwd or local_repository_review)
                     and (reply[1] if (reply := __import__("plangraph.planner.jev_shadow", fromlist=["guarded"]).guarded(lambda: json.loads(overflow.subprocess.check_output([__import__("plangraph.spawner.host_ready_source", fromlist=["build_target_binary"]).build_target_binary(), "place", "--overflow-compare"], input=json.dumps(dict(role=role, native=native, explicit_cwd=explicit_cwd, review_diff=(card or {}).get("diff_ref") is not None, explicit_host=bool((card or {}).get("host")))).encode(), stderr=overflow.subprocess.DEVNULL, timeout=15)), 16))[0] == "ok" and isinstance(reply[1], bool) else native or role == "review" and (card or {}).get("diff_ref") is not None))
    if review_workspace:
        remote_first = False
        compare_local = not (placed or pinned_cwd)
    if placed or local_repository_review:
        config['hosts'] = {}
    # A repository review without a diff still needs orchestration fallback health.
    if placed and not local_repository_review:
        remote_first = False
    if declared_bundle:
        remote_first = True
    if remote_required:
        remote_first, compare_local = True, False
    elif native and orchestration_only and not placed:
        remote_first, compare_local = True, True
    local_worker = not orchestration_only and (bool(local_host) or bool(native_writer_review(card)))
    if preview and not (remote_first or compare_local):
        return None
    checkout_head = None  # pinned once a remote host is chosen: only a shipped checkout must be clean
    role_mb, floor = overflow.local_limits(registry, role)
    _, memory = resources(service)
    named = (options.get('cwd') or (card or {}).get('cwd') or
             ((card or {}).get('diff_ref') or {}).get('repo') or (card or {}).get('repo'))
    repo = Path(named or getattr(service.runner, 'default_cwd', None) or os.getcwd()).resolve()
    movable = not named  # A run with no checkout named anywhere may be placed on any work drive.
    from .host_ready import NO_BUILD_ROLES, local_disk_admission
    needs_cargo = native or role not in NO_BUILD_ROLES
    def writer_place_refusal():
        """Read current local occupancy at each admission attempt."""
        if native:
            if overflow.live_native_writers(dict(profile=local_writer_profile, card=card, places=places, state=str(state)), 'capacity')[0] >= places:
                return overflow.NO_WRITER_PLACE

    def disk_admission():
        options.pop('_cargo_build', None)
        if remote_required:
            return None, 'no_ready_host: local host is orchestration-only'
        if refusal := writer_place_refusal():
            return None, refusal
        if declared_bundle:
            return None, 'declared review bundle needs a registered remote worker'
        refusal = overflow.worker_host_refusal(local, state)
        if refusal:
            return None, refusal
        if review_workspace and not local_worker:
            return None, 'review workspace requires a registered worker host'
        with capture_cargo_admission(None if review_workspace else options):
            return local_disk_admission(repo, service, role, movable=movable, **({'native': True} if native else {}))

    selected, disk = disk_admission()

    def use_local():
        if declared_bundle:
            raise SpawnRefused('declared review bundle needs a registered remote worker')
        if selected is not None:
            options['cwd'] = selected

    def release_queue(record=None):
        """Link a capacity receipt to the admitted run and release older transient queues."""
        if queued is None:
            return None
        if 'queue_position' in queued:
            if record is None:
                # The target rechecks key ownership before publishing the actual run.
                # Keep the queue receipt for its caller while releasing its lane keys.
                service._save(dict(queued, origin_receipt=True))
                options['_writer_queue'] = queued
                return None
            return _close_queue(service, queued, status='completed', child_run_id=record['run_id'])
        return _close_queue(service, queued)

    def local_readiness_refusal(public):
        check_general = compare_local and public and overflow.remote_open(config, local)  # a closed remote needs no comparison
        if not local:
            return None
        try:
            row = overflow.read_readiness(local)
        except (OSError, ValueError, TypeError, KeyError):
            return 'local readiness missing or malformed' if check_general else None
        if refusal := overflow.startup_refusal(row, needs_cargo):
            return refusal
        if refusal := overflow.readiness_leg_refusal(row, selected_leg):
            return refusal
        if native and row['fresh'] and row.get('sandbox_ok') is False:
            return overflow.sandbox_refusal(row)
        if not check_general:
            return None
        if row['ok'] is not True:
            return 'local readiness failed'
        return None if row['fresh'] else 'local readiness stale'
    if (not (remote_first or compare_local) and not disk
            and not overflow.memory_refusal(memory, role_mb, floor)
            and not local_readiness_refusal(public=False)):
        if native or placed:
            options['_placement'] = dict(host=local, reason=os.environ.get(
                'PLANGRAPH_PLACEMENT_REASON', 'local room'), free_mb=memory)
        return use_local()
    public = overflow.repos_public(config, repo, (card or {}).get('diff_ref'))
    def load_rows():
        rows = overflow.apply_worker_refusals(overflow.ready_records(config, role), state)
        for row in rows.values():
            if refusal := overflow.startup_refusal(row, needs_cargo):
                row.setdefault('refusal', refusal)
        if native:
            for name, row in rows.items():
                profile = overflow.native_writer_profile(registry, name)
                controller = row.get('orchestration_only') is True or profile.get('orchestration_only') is True
                if not controller and 'roles' in row and role not in row['roles']:
                    row.setdefault('refusal', 'role not enabled')
                occupied, capacity = overflow.live_native_writers(dict(profile=profile, card=card, places=overflow.writer_places(dict(profile, orchestration_only=controller), row.get('writer_cores'), row.get('mem_total_mb')), occupancy=row.get('live_native_writers')), 'capacity')
                if controller:
                    row['placement_fallback'] = True
                if capacity == 0 or (capacity is not None and type(occupied) is int and occupied >= capacity):
                    row.setdefault('refusal', overflow.NO_WRITER_PLACE)
                elif (reason := overflow.sandbox_refusal(row)):
                    row.setdefault('refusal', reason)
                elif type(row.get('disk_free_gb')) is not int or row['disk_free_gb'] < 5:
                    row.setdefault('refusal', 'disk_low: need 5 GB free to start')
        if review_workspace:
            for name, row in rows.items():
                host = overflow.host_config(registry, name)
                if not host or host.get('orchestration_only') is True or row.get('orchestration_only') is True:
                    row.setdefault('refusal', 'review workspace requires a registered worker host')
                elif row.get('disk_free_gb') is None:
                    row.setdefault('refusal', 'review workspace requires a disk readiness measurement')
        rows.pop(local, None)
        return rows
    rows, held = load_rows(), {}  # held: what hosts refused, kept across readiness refreshes
    def local_health(disk):
        readiness = local_readiness_refusal(public)
        if readiness and readiness.startswith(overflow.SANDBOX_UNAVAILABLE):
            return readiness
        return disk or readiness or (overflow.local_health_refusal(config, memory) if remote_first else None)

    health = local_health(disk)
    sandbox_blocked = health and health.startswith(overflow.SANDBOX_UNAVAILABLE)
    retry_native_disk = native and disk and disk.startswith(('disk_low:', 'cargo_target_cap:'))
    may_queue = (queue_policy[1] is True) if (queue_policy := __import__("plangraph.planner.jev_shadow", fromlist=["guarded"]).guarded(lambda: json.loads(overflow.subprocess.check_output([__import__("plangraph.spawner.host_ready_source", fromlist=["build_target_binary"]).build_target_binary(), "place", "--overflow-queue"], input=json.dumps(dict(remote_first=bool(remote_first), preview=bool(preview), sandbox_blocked=bool(sandbox_blocked), retry_native_disk=bool(retry_native_disk), placed=bool(placed), compare_local=bool(compare_local), public=bool(public))).encode(), stderr=overflow.subprocess.DEVNULL, timeout=15)), 16))[0] == "ok" else not (remote_first or preview or sandbox_blocked) and (retry_native_disk or not (placed or compare_local))
    queued, window = options.get('_writer_queue'), admission_window() if may_queue else 0
    target_refusal = None
    attempted_remote = False
    remote_deadline = (time.monotonic() + 300
                       if remote_required and public and config.get('hosts') and not pinned_cwd and not preview
                       else None)
    flags = []
    for key in ('role', 'model', 'leg', 'override_reason', 'review_of', 'review_scope'):
        if options.get(key) is not None:
            flags.extend(('--' + key.replace('_', '-'), str(options[key])))
    for family in options.get('writer_families', ()):
        flags.extend(('--exclude-family', family))
    for key in ('seats', 'no_fallthrough', 'require_bench', 'run_worktree'):
        # The remote has no benchmark rows to satisfy a strict bench routing the controller already did.
        if options.get(key) and not (key == 'require_bench' and options.get('benchmark') is not None):
            flags.append('--' + key.replace('_', '-'))
    try:
        while True:
            if queued is not None and _queue_status(service, queued) != 'queued':
                return service.result(queued['run_id'])
            decision = overflow.decide(memory, role_mb, floor, rows, public, local_host=local, explicit_host=None if placed or pinned_cwd else (card or {}).get('host'),
                                       remote_first=remote_first, local_refusal=health,
                                       host_order=tuple(config.get('hosts', {})), compare_local=compare_local,
                                       local_fallback=local_host.get('placement_fallback', False) or
                                       (native and orchestration_only),
                                       last_resort=(development_last_resort or
                                                    (orchestration_only and explicit_cwd and role == 'implement'))
                                       and not local_repository_review,
                                       remote_required=remote_required, leg=selected_leg)
            if orchestration_only and explicit_cwd and decision.host is None and not public:
                decision = overflow.Decision(None, decision.reason + '; explicit cwd cannot be placed: repository is not public')
            placement = dict(host=decision.host or (None if remote_required else local), reason=decision.reason,
                             free_mb=rows[decision.host]['mem_available_mb'] if decision.host else memory)
            if preview:
                return dict(placement, overflow_remote=True) if decision.host else placement
            if ((compare_local or (native and queued is not None and not remote_first))
                    and decision.host is None and not health and not overflow.memory_refusal(memory, role_mb, floor)):
                if (settled := release_queue()) is not None:
                    return settled
                options['_placement'] = placement
                return use_local()
            if remote_first and not remote_required:
                options['_placement'] = placement
                if decision.host is None and decision.reason.startswith('local_fallback_no_remote'):
                    return use_local()
            if decision.host is None:
                capacity_wait = native and (health == overflow.NO_WRITER_PLACE or
                    (public and any(row.get('refusal') == overflow.NO_WRITER_PLACE for row in rows.values())))
                if remote_deadline is not None and not attempted_remote and not capacity_wait:
                    remaining = remote_deadline - time.monotonic()
                    if remaining > 0:
                        if queued is None:
                            queued = _open_queue(service, role, decision, remaining, card=card,
                                                 options=options, placement=placement)
                        _sleep(min(admission_poll(), remaining))
                        rows = load_rows()
                        continue
                if capacity_wait and placed:
                    record = dict(run_id='run-' + uuid.uuid4().hex,
                                  **placement_refusal(overflow.NO_WRITER_PLACE, held, config.get('hosts')))
                    break
                if capacity_wait or (queued and queued.get('reason') == overflow.NO_WRITER_PLACE):
                    window = min(86400, admission_window(86400))
                if remote_required and queued is not None and not capacity_wait:
                    if target_refusal is None:
                        refused = placement_refusal(decision.reason, held, config.get('hosts'))
                        refused.setdefault('error', decision.reason)
                        return _close_queue(service, queued, **refused, placement=placement,
                                            retry_at=time.time() + admission_poll())
                    if (settled := _close_queue(service, queued)) is not None:
                        return settled
                    queued = None
                if window > 0 and queued is None:
                    queued = _open_queue(service, role, overflow.Decision(None, overflow.NO_WRITER_PLACE)
                                         if capacity_wait else decision, window, local, card, options)
                if queued is not None:
                    if time.time() < queued['queued_until']:
                        _sleep(min(admission_poll(), max(queued['queued_until'] - time.time(), 0)))
                        _, memory = resources(service)
                        selected, disk = disk_admission()
                        health = local_health(disk)
                        rows = load_rows()
                        if not capacity_wait and not health and not overflow.memory_refusal(memory, role_mb, floor):
                            taken = _close_queue(service, queued)
                            if taken is not None:
                                return taken
                            if native: options['_placement'] = dict(host=local, reason='local room', free_mb=memory)
                            return use_local()
                        continue
                    if target_refusal is None:
                        return _close_queue(service, queued, **placement_refusal(
                            queued['reason'] if capacity_wait else decision.reason,
                            held, config.get('hosts'), window=window))
                    if (settled := _close_queue(service, queued)) is not None:
                        return settled
                if target_refusal is not None:
                    record, placement = target_refusal
                    record['placement'] = placement
                    break
                record = dict(run_id='run-' + uuid.uuid4().hex,
                              **placement_refusal(decision.reason, held, config.get('hosts')))
                if remote_required:
                    record.setdefault('error', decision.reason)
                    record['retry_at'] = time.time() + admission_poll()
                break
            name = decision.host
            attempted_remote = True
            if placed_cwd and checkout_head is None:
                checkout_head = overflow.clean_checkout_head(cwd)
            try:
                if pinned_cwd:
                    raise overflow.RemoteRefusal('explicit cwd cannot overflow to another checkout')
                if refusal := overflow.worker_host_refusal(name, state):
                    raise overflow.RemoteRefusal(refusal)
                target = dict(config['hosts'][name], placement_reason=decision.reason,
                              public_repo_ids=config.get('public_repo_ids', {}))
                forwarded = card or {}
                if checkout_head:
                    if not (target.get('registry') and target.get('remote_placement') is True):
                        raise overflow.RemoteRefusal('remote placement disabled for this worker')
                    forwarded = dict(forwarded, repo=cwd)
                    forwarded.pop('cwd', None)
                elif explicit_cwd:
                    if not (target.get('registry') and target.get('remote_placement') is True):
                        raise overflow.RemoteRefusal('explicit cwd cannot overflow to another checkout')
                    # A matching source cwd has served its purpose. The worker uses its registered repo.
                    forwarded = dict(forwarded, review_workspace=True)
                    forwarded.pop('cwd', None)
                result = overflow.remote_spawn(name, target, forwarded,
                                               options.get('prompt', ''), flags, automatic=True,
                                               **({'checkout_head': checkout_head} if checkout_head else {}))
                refusal = 'remote spawn failed'
            except overflow.RemoteRefusal as exc:
                result, refusal = None, str(exc)
                if native and exc.receipt is not None and refusal != overflow.NO_WRITER_PLACE:
                    target_refusal = retain_target_refusal(target_refusal, exc.receipt, placement)
            except (OSError, ValueError, KeyError, TypeError) as exc:
                result, refusal = None, overflow.failure_reason(exc)
            if result is not None:
                release_queue(result)
                if 'seat_group' in result:
                    return dict(result, overflow_reason=decision.reason, placement=placement)
                record = native_receipt(dict(result, host=name, overflow_reason=decision.reason, overflow_remote=True))
                if checkout_head:
                    from .notify import spawn_command
                    record['wait_cmd'] = spawn_command('wait', record['run_id'])
                record.setdefault('status', 'unknown')
                break
            rows[name]['refusal'] = keep_lane(held, name, refusal)
    except Exception as exc:
        if queued is not None:
            _close_queue(service, queued, status='failed', exit_code=1, reason='admission_failed',
                         error=f'admission failed: {type(exc).__name__}')
        raise
    if remote_first or compare_local:
        record.update(host=placement['host'], placement=placement)
    record.setdefault('role', role or 'implement')
    record.setdefault('started', time.time())
    if placement.get('host'):
        record.setdefault('host', placement['host'])
    from .item_key import annotate_card_identity, annotate_item
    from .notify import annotate_native
    annotate_item(record, card)
    annotate_card_identity(record, card)
    annotate_native(record, card)
    if native and record['status'] == 'refused' and not record.get('origin_receipt'):
        record.setdefault('ended', time.time())
    return record


# These children expose skill tools, but no repository/shell tools (D-4681).

def annotate_review_warning(record):
    from plangraph.planner.legs import REVIEW_UNFIT_SEATS
    model = (record.get('chosen_leg') or {}).get('model')
    if (record.get('role') == 'review' and (record.get('plan') or {}).get('p_source') == 'override'
            and model in REVIEW_UNFIT_SEATS):
        warning = 'review_unfit: ' + model
        if warning not in record.setdefault('warnings', []):
            record['warnings'].append(warning)



class SeatSpawnMixin:

    _seat_reasons = staticmethod(seat_reasons)
    _sync_seat = staticmethod(sync_seat)

    def admit_spawn(self, options, *, card=None):
        """Check admission and persist any queued or remote run through the service."""
        record = admit(self, options, card=card)
        if record is not None and 'seat_group' in record:
            from .seat_artifact import save_remote_review_group
            save_remote_review_group(self, record)
        elif record is not None:
            self._save(record)
        return record

    async def spawn(self, *args, **kwargs):
        options = {}
        cargo_scope = None
        try:
            bound = inspect.signature(self._spawn).bind(*args, **kwargs)
            options = dict(bound.arguments)
            card = options.get('card')
            from plangraph.planner.route_policy import refuse_card_sandbox
            refuse_card_sandbox(card)
            if (card or {}).get('run_kind') == 'native-codex':
                from .overflow import native_repo
                native_repo(card)
            from plangraph.retired_models import check_retired
            check_retired(options)
            check_retired(card)
            from .prompt_input import resolve_cwd
            cwd = await asyncio.to_thread(resolve_cwd, options.get('cwd'), card)
            if cwd is not None:
                options['cwd'] = bound.arguments['cwd'] = cwd
            from .prompt_guard import admit_prompt
            if options.get('_plan') is None:
                from .inline_diff import refuse_empty_diff  # one card error before admission, routing or any leg
                await asyncio.to_thread(refuse_empty_diff, card, options.get('role'), dry_run=options.get('dry_run'))
            if options.get('role', 'implement') == 'implement':
                admit_prompt(options.get('prompt'), SpawnRefused)
            parent_admitted = getattr(self, '_parent_admitted', False)
            self._parent_admitted = False
            admitted = None if parent_admitted else await asyncio.to_thread(self.admit_spawn, options, card=card)
            if admitted is not None:
                return admitted
            pin = options.pop('_cargo_build', None)
            if parent_admitted and BUILD_PIN in os.environ:
                pin = await asyncio.to_thread(build_target)
            cargo_scope = CARGO_BUILD.set(pin)
            if (card or {}).get('run_kind') == 'native-codex':
                from .overflow import NO_WRITER_PLACE, WriterPlaceUnavailable, native_spawn
                while True:
                    try:
                        record = await native_spawn(self, card, options)
                        break
                    except WriterPlaceUnavailable as exc:
                        if os.environ.get('PLANGRAPH_PLACED_HOST'):
                            record = self.save_refusal(exc, card=card, placement=options.get('_placement'),
                                                       reason=NO_WRITER_PLACE)
                            break
                        # Another admission won the final place. Reenter the same placement queue.
                        CARGO_BUILD.reset(cargo_scope)
                        cargo_scope = None
                        record = await asyncio.to_thread(self.admit_spawn, options, card=card)
                        if record is not None:
                            break
                        cargo_scope = CARGO_BUILD.set(options.pop('_cargo_build', None))
                if queued := options.get('_writer_queue'):
                    _close_queue(self, queued, status='completed', child_run_id=record['run_id'])
                return record
            if getattr(self, 'fresh_tree', False) and not options.get('dry_run'):
                return await fresh_spawn(self, options, admission_passed=admitted is None)
            if card and card.get('findings') and options.get('role', 'implement') == 'implement':
                from .fixer import split_findings, render_fixer_brief
                from plangraph.settings import admit_fixer_threshold
                # No keeper item is held here: the trusted layers are global
                # and the card's project/phase layers may only tighten (R3).
                groups = split_findings(card['findings'], limit=admit_fixer_threshold(card=card))
                briefs = [admit_prompt(render_fixer_brief(g), SpawnRefused) for g in groups]
                if len(groups) > 1:
                    async def dispatch(group, brief):
                        child = dict(card, findings=list(group))
                        child_options = dict(options, card=child, prompt=brief)
                        return await self._spawn(**child_options)
                    return {'writers': await asyncio.gather(*(dispatch(g, b) for g, b in zip(groups, briefs)))}
                options['prompt'] = briefs[0]
                return await self._spawn(**options)
            if options.get('cwd') is not None:
                bound.arguments['cwd'] = options['cwd']
            dispatch_kwargs = bound.kwargs
            if '_placement' in options:
                dispatch_kwargs['_placement'] = options['_placement']
            return await self._spawn(*bound.args, **dispatch_kwargs)
        except Exception as exc:
            refused = self.save_refusal(
                exc, options.get('role', kwargs.get('role', args[2] if len(args) > 2 else 'implement')),
                card=options.get('card', kwargs.get('card', args[0] if args else None)),
                dry_run=options.get('dry_run', kwargs.get('dry_run', False)),
                **({'placement': options['_placement']} if options.get('_placement') else {}))
            if queued := options.get('_writer_queue'):
                _close_queue(self, queued, status='completed', child_run_id=refused['run_id'])
            raise
        finally:
            if cargo_scope is not None:
                CARGO_BUILD.reset(cargo_scope)

    def _annotate_spawn(self, record, prompt, card, cwd, plan, explicit):
        """Surface explicit-leg advisories before the first save or launch."""
        from .context_pack import annotate
        pack = annotate(record, prompt, card, cwd)
        if record.get('chosen_leg'):
            annotate_review_warning(record)
        return pack

    async def _prepare_leg_prompt(self, prompt, card, role, leg, pack=None,
                                  document_review=False, deadline=None):
        """Keep Git/context packaging off the RPC loop and inside the review budget."""
        from .inline_diff import InlineDiffError
        remaining = None if deadline is None else deadline - time.time()
        if remaining is not None and remaining <= 0:
            raise InlineDiffError('review prompt packaging deadline exceeded')
        work = asyncio.to_thread(self._leg_prompt, prompt, card, role, leg, pack,
                                 document_review=document_review,
                                 diff_timeout=60 if remaining is None else min(60, remaining))
        try:
            return await asyncio.wait_for(work, timeout=remaining)
        except asyncio.TimeoutError:
            raise InlineDiffError('review prompt packaging deadline exceeded') from None

    async def _launch_leg(self, record, chosen, *, routed=False, **options):
        """One normal launch, at most one capped review retry; never recurse or reroute."""
        from .exit_outcome import stamp_harness
        stamp_harness(record, chosen)
        if record.get('role') == 'review':
            from plangraph.review.family import FamilyError, writer_headers
            try:
                options['headers'] = dict(options.get('headers') or {},
                    **writer_headers(record.get('given_writer_families') or [],
                                     allow_empty=record.get('review_document') == 'train_delta'))
            except FamilyError as exc:
                raise SpawnRefused(str(exc)) from None
            if record.get('item_key') and not (options.get('dry_run') or record.get('native_writer_run')):
                from subprocess import SubprocessError
                from .notify import KeeperRefused, KeeperSink
                sink = KeeperSink()
                if sink.url and sink.token_file and not record.get('request', {}).get('verdict_binding'):
                    cwd = options.get('cwd') or record.get('cwd') or getattr(self.runner, 'default_cwd', None)
                    try:
                        await asyncio.to_thread(sink.admit_seat_verdict, record, cwd)
                    except KeeperRefused as exc:
                        hint = '; omit --item when reviewing a train' if exc.status == 409 else ''
                        raise SpawnRefused(f'seat admission failed: {exc}{hint}') from None
                    except (OSError, ValueError, SubprocessError) as exc:
                        raise SpawnRefused(f'seat admission failed: {type(exc).__name__}') from exc
                    self._save(record)
        if record.get('cwd') is not None:
            options.setdefault('cwd', record['cwd'])
        if 'allow_shas' in options:
            params = inspect.signature(self.runner.spawn).parameters
            if 'allow_shas' not in params and not any(
                    p.kind is inspect.Parameter.VAR_KEYWORD for p in params.values()):
                options.pop('allow_shas')
        async def launch(prompt_record, **kwargs):
            job = await self.runner.spawn(prompt_record=prompt_record, chosen=chosen, **kwargs)
            self._running_records[job.job_id] = record
            process = self.runner._processes.get(job.job_id)
            owned = getattr(self.runner, '_owned', {}).get(job.job_id, {})
            record.update(job_id=job.job_id, pid=process.pid if process else None,
                cwd=getattr(job, 'cwd', None) or getattr(self.runner, 'default_cwd', os.getcwd()))
            if routed:
                record.update(writer_family=chosen.family,
                    **{k: bool(v) if k == 'job_object' else v for k, v in owned.items() if k != 'pid'})
            else:
                record.update(pid_start=owned.get('pid_start'),
                    **{k: v for k, v in owned.items() if k in ('job_name', 'escapees')})
            self._save(record)
            task = self.runner._tasks.get(job.job_id)
            if task:
                if not routed:
                    await asyncio.shield(task)  # preserve base dispatch's inner/outer cancellation contract
                else:
                    await asyncio.wait([task])  # monitor cancellation ends the leg, not dispatch
                    if task.cancelled():
                        from .cancel_job import publish_cancel
                        publish_cancel(job)
                    elif task.exception() is not None:
                        raise task.exception()
            if kwargs.get('reasoning_cap') and self._path(record['run_id']).with_name('cancelled').exists():
                job.status = 'cancelled'
            return job

        def protected(job):
            return (job.status not in ('completed', 'failed')
                or record.get('status') in ('cancelled', 'timeout', 'timed_out', 'stalled')
                or getattr(job, 'survivors', ()) or record.get('reason') in
                ('cancelled', 'timeout', 'timed_out', 'stalled', 'kill_incomplete', 'git_config_mutated', 'writer_no_changes')
                or any(e.get('event') in ('watchdog_timeout', 'watchdog_stalled', 'disk_run_stopped') for e in job.events))

        def exhausted(job):
            if record.get('role') != 'review' or protected(job):
                return None
            return next((e for e in getattr(job, 'events', ())
                         if e.get('event') == 'opencode_reasoning_exhausted'), None)

        def record_attempt(job):
            record['attempts'].append(dict(leg=asdict(chosen), job_id=job.job_id,
                status='failed', skip_reason='reasoning_output_limit',
                served_model=job.served_model, served_family=job.served_family,
                served_witness_reason=job.served_witness_reason,
                **(dict(request_side_model=job.request_side_model, witness_kind=job.witness_kind) if routed else {}),
                stdout_tail=job.stdout, stderr_tail=job.stderr, events=job.events))
            record.setdefault('events', []).extend(job.events)

        job = await launch(**options)
        evidence = exhausted(job)
        if evidence is None:
            return job
        if self._path(record['run_id']).with_name('cancelled').exists():
            job.status = 'cancelled'
            return job
        limits = options.get('watchdog') or {}
        cap, deadline = limits.get('max_s', 1500), limits.get('deadline')
        if deadline is None and cap is not None: deadline = record['started'] + cap
        remaining = deadline - time.time() if deadline is not None else float('inf')
        if evidence.get('cap_available') and not record.get('reasoning_retry') and remaining > 30:
            record_attempt(job)
            record['events'].append(dict(event='reasoning_capped_retry', leg=chosen.id,
                                         thinking='disabled'))
            record['reasoning_retry'] = 1  # durable before launching the sole retry
            self._save(record)
            job = await launch(**dict(options, reasoning_cap=True,
                watchdog=dict(limits, max_s=remaining if deadline is not None else None, hard_max=True)))
            if protected(job):
                return job
            cap_unavailable = any(e.get('event') == 'render_refused' and
                str(e.get('reason', '')).startswith('reasoning_output_limit:') for e in job.events)
            if exhausted(job) is None and not cap_unavailable:
                return job
        job.status, job.exit_code = 'failed', job.exit_code or 1
        job.events.append(dict(event='reasoning_output_limit'))
        record_attempt(job)
        if routed:
            record.update(request_side_model=job.request_side_model, witness_kind=job.witness_kind,
                served_model_mismatch=any(e.get('event') == 'served_model_mismatch' for e in job.events))
        record.update(status='failed', reason='reasoning_output_limit', exit_code=job.exit_code,
            served_model=job.served_model, served_family=job.served_family,
            served_witness_reason=job.served_witness_reason,
            writer_family=chosen.family if job.served_family in (None, '', 'unwitnessed') else job.served_family,
            stdout_tail=record.get('stdout_tail', '') + job.stdout,
            stderr_tail=record.get('stderr_tail', '') + job.stderr)
        self._save(record)  # terminal evidence must survive even if the caller never saves again
        return job

    def _leg_prompt(self, prompt, card, role, leg, pack=None, document_review=False, diff_timeout=60,
                    *, prepared=False, defer_inline_diff=False):
        """Assemble one leg's payload, then enforce its request limit."""
        from .target import quota_paused
        from plangraph.routing_errors import SpawnRefused
        if quota_paused(getattr(self, 'state', None) or getattr(self, '_state', None), role, leg):
            raise SpawnRefused('quota pause')
        from . import context_pack
        from .target import effective_leg
        if not prepared:
            leg = effective_leg(leg, card, role)
        prompt = self._unbounded_leg_prompt(prompt, card, role, leg, pack, document_review, diff_timeout,
                                            defer_inline_diff=defer_inline_diff)
        return context_pack.bound_prompt(prompt, leg.max_request_tokens)

    def _unbounded_leg_prompt(self, prompt, card, role, leg, pack=None, document_review=False, diff_timeout=60,
                              *, defer_inline_diff=False):
        """The prompt one leg gets: an inline-only leg gets the card's context pack (D-3622), a review leg its diff.

        ``pack`` is the spawn's one ``context_pack.annotate`` result (D-3649); without it the pack is built here.
        ``document_review`` allows explicit ``--leg`` document reviews and dry-run planning; live routed
        inline-only review legs need the card's diff and refuse without ``diff_ref`` (r3).
        Go tools-mode review seats read the checkout directly."""
        from plangraph.planner.route_policy import train_delta_document
        from plangraph.planner.legs import mimo_pro_review
        from .prompt_guard import admit_toolless
        if train_delta_document(card, role) and not mimo_pro_review(leg, role):
            return prompt
        if not isinstance(prompt, str):
            admit_toolless(prompt, role, leg, SpawnRefused)
        if getattr(leg, 'tool_mode', 'tools') == 'inline-only':
            from . import context_pack
            prompt = context_pack.pack_prompt(
                prompt, card, getattr(self.runner, 'default_cwd', None) or os.getcwd(),
                pack, review=role == 'review')
        from .inline_diff import needs_inline_diff, refuse_oversized_diff
        if (not defer_inline_diff and (role == 'review' or role == 'judge' and card.get('diff_ref') is not None
             and getattr(leg, 'tool_mode', 'tools') in ('prompt-only', 'inline-only'))
                and needs_inline_diff(leg, card)):
            from .inline_diff import InlineDiffError, inline_diff_prompt
            try:
                reference = card.get('diff_ref')
                if reference is not None and mimo_pro_review(leg, role):
                    from .service import exact_inline_diff_ref
                    reference = exact_inline_diff_ref(reference, diff_timeout)
                prompt = inline_diff_prompt(prompt, reference, max_chars=leg.max_request_tokens * 3,
                                            allow_document=document_review, timeout=diff_timeout)
            except InlineDiffError as exc:
                refuse_oversized_diff(exc, leg)
                raise
        admit_toolless(prompt, role, leg, SpawnRefused)
        return prompt

    async def _spawn_seats(self, *, card, prompt, role, writer_families, review_of, model, leg,
                           **options):
        """One review run per seat ``route`` picked; callers never name legs (D-3198).

        Reserve entire canonical families, not individual spare indices, so
        alternate legs of one family can never belong to different slots.
        """
        from plangraph.planner.routing import SpawnRefused
        if role != 'review' or model is not None or leg is not None:
            raise SpawnRefused('seats needs role review without model or leg')
        plan = self._route(card, role, writer_families, review_of,
                           benchmark=options.pop('benchmark'), require_bench=options.pop('require_bench'))
        if plan.error:
            from plangraph.planner.seats import plan_refusal_reason
            refused = SpawnRefused(plan_refusal_reason(plan))
            refused.reason, refused.skipped = refused.args[0], [dict(row) for row in plan.skipped]
            raise refused
        from plangraph.planner.seats import with_head_writers
        writers = with_head_writers(card, role, writer_families)
        if review_of:
            source = self.result(review_of)
            writers.extend(source.get('given_writer_families') or [source.get('writer_family')])
        group = 'seats-' + uuid.uuid4().hex
        options = dict(options, card=card, prompt=prompt, role=role,
                       writer_families=writer_families, review_of=review_of)
        runs = await launch_seat_slots(self, plan, writers, group, options)
        first = runs[0]
        smart = "smart_review_seat" in plan.reasons and not options.get('no_fallthrough') and isinstance(first, dict)
        task = self.tasks.get(first['run_id']) if smart and first.get('status') == 'running' else None
        pending = smart and (task is not None or (options.get('wait_seconds') is not None
                                                  and weak_pair_after_smart(plan, first) is not None))
        envelope = publish_seat_group(self, group, runs, pending_replacement=pending)
        if smart:
            if pending:
                self.tasks[first['run_id']] = asyncio.create_task(
                    finish_smart_group(self, plan, writers, envelope, options, task))
            else:
                await finish_smart_group(self, plan, writers, envelope, options)
        return envelope

    def _save_seat_group(self, envelope):
        from .seat_artifact import save_group_receipt
        save_group_receipt(self.state, envelope)
