"""Per-host card dispatch and private run records shared by CLI and MCP."""
from __future__ import annotations
from .env_redact import allow_shas_for_run, first_reason, harness_limit_line, redact, unavailable_reason
from .gateway_witness import witness_order, witness_gate_legs
from .exit_outcome import (REVIEW_CHECKOUT_DIRTY, dead_leg, failure_reason, fallthrough_reason,
                           refusal_record, release_attempts, terminal_reason)
from .git_guard import annotate_tree, prepare_worktree, selected_checkout, writer_launch, run_tree
from .stderr_capture import clean_attempts, write_stderr_log
from plangraph.routing_errors import ParameterRefused
from plangraph.planner.seats import plan_refusal_reason, seat_family, with_head_writers
from plangraph.planner.routing import CODEX_LIMITED
from dataclasses import asdict, replace
from pathlib import Path
import asyncio, hashlib, json, os, socket, time, uuid
from .runner import SpawnerRunner
from .cancel_recorded import cancel_recorded
from .remote_ps import native_receipt, publish_run_record
from .seat_spawn import SeatSpawnMixin
from .seat_artifact import bounded_review_stop
from .private_io import SAVE_READ_ATTEMPTS, read_text_retry
from .output_keep import OUTPUT_KEEP, keep_output
from .item_key import annotate_item, batch_members, valid_item
from .base_fresh import admit_base

#: Exit code of a check refused before any command; worker-core env_check::PREFLIGHT_EXIT.
CHECK_PREFLIGHT_EXIT = 20

def exact_inline_diff_ref(reference, timeout):
    """Resolve moving refs before assembling a MiMo inline request."""
    import subprocess
    from plangraph.planner.seats import _check_diff_ref
    from plangraph.routing_errors import SpawnRefused
    from .inline_diff import InlineDiffError
    from .prompt_input import checkout_env
    try:
        _check_diff_ref(reference)
        deadline = time.monotonic() + timeout
        return dict(reference, **{
            key: subprocess.check_output(
                ['git', '-C', reference['repo'], 'rev-parse', '--verify', '--end-of-options',
                 reference[key] + '^{commit}'], stdin=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                env=checkout_env(), text=True, encoding='utf-8', errors='replace',
                timeout=max(0, deadline - time.monotonic())).strip()
            for key in ('base', 'head')
        })
    except SpawnRefused as exc:
        raise InlineDiffError(str(exc)) from None
    except (OSError, subprocess.SubprocessError):
        raise InlineDiffError('git diff failed: cannot bind base and head commits') from None


def remote_native_running(record):
    """True for a native Codex, review or check run placed on another host that is not settled yet;
    only these need a remote refresh.

    A receipt saved with a terminal status but no `ended` is unsettled too: the target writes the status first."""
    from .remote_ps import refreshed_remotely
    return (refreshed_remotely(record)
            and bool(record.get('overflow_remote'))
            and (record.get('status') == 'running'
                 or (record.get('ended') is None and record.get('status') not in ('queued', 'dry_run'))))


def claim_first_dispatch(prompt_record):
    """Commit the handoff before process creation so the watchdog can fence it."""
    from .host_ready_source import CARGO_BUILD, check_build_pin
    check_build_pin(CARGO_BUILD.get())
    if prompt_record is None:
        return
    path, record, save = prompt_record
    if record.get('review_checkout') and path.with_name('cancelled').exists():
        record.update(status='cancelled', exit_code=1)
        raise asyncio.CancelledError
    if isinstance(record.get('plan'), dict) and not record.get('dispatch_started'):
        record['dispatch_started'] = True
        save(record)
    if record.get('status') == 'stalled_no_leg':
        raise RuntimeError('first dispatch expired before launch')


class SpawnService(SeatSpawnMixin):
    code_tree = staticmethod(run_tree)
    client_probe = None   # name -> is the harness client installed on the placed host; None = the host's PATH
    def __init__(self, runner=None, state=None, leg_reader=None):
        self.fresh_tree = False  # Public CLI/MCP opt in; child supervisors never recurse.
        self.runner = runner or SpawnerRunner()
        self.state = Path(state or os.environ.get('PLANGRAPH_SPAWN_STATE',
            Path(os.environ.get('XDG_STATE_HOME', Path.home() / '.local/state')) / 'plangraph'))
        from plangraph.routing_support.leg_state_flag import initialize
        from .hung_capture import HungBoundary
        from .overflow import local_unserved_models
        leg_reader = initialize(self, leg_reader, HungBoundary, local_unserved_models)
        if leg_reader is not None and hasattr(self.runner, '__dict__') and not hasattr(self.runner, 'leg_reader'):  # probes share the planner cache
            self.runner.leg_reader = leg_reader
        self.tasks, self._running_records, self._stderr_captures = {}, {}, {}   # run tasks; job id -> record (Q13/M8)
    def _path(self, run_id):
        if not isinstance(run_id, str) or not run_id.startswith('run-') or not run_id[4:].isalnum():
            raise ValueError('unknown run id')
        return self.state / 'runs' / run_id / 'record.json'
    def result(self, run_id, **read_retry):
        """Read one run record; retry options forward to read_text_retry."""
        try:
            record = json.loads(read_text_retry(self._path(run_id), **read_retry))
            return record
        except FileNotFoundError:
            raise ValueError('unknown run id') from None

    async def refresh_result(self, run_id):
        """Refresh remote evidence off the event loop; result() stays a local read."""
        record = self.result(run_id)
        if remote_native_running(record):
            from .remote_ps import native_result
            record = await asyncio.to_thread(native_result, record)
            self._save(record)
        from .exit_outcome import with_stale
        return with_stale(record)

    def _save(self, record):
        native_receipt(record); self._sync_seat(record)
        effort = (record.get("plan") or {}).get("effort") if isinstance(record.get("plan"), dict) else None
        if effort:
            record["attempt_capture"] = 1
            assigned = effort.get("lowered")
            if assigned is not None:
                event = dict(event="effort_level_lowered", ts=record.get("started"),
                             item=record.get("item_key") or "adhoc", assigned=assigned,
                             reason=effort["reason"])
                events = record.setdefault("events", [])
                if event not in events:
                    events.append(event)
        if not self._path(record['run_id']).exists():
            annotate_tree(record)
            if record.get('tree_sha') is None:
                record.setdefault('tree_absent', 'spawner code checkout identity unavailable at process startup')
        from .notify import inbox_lock
        from .runner import redact
        from .seat_artifact import publish
        from .env_redact import IDENTIFIER_KEYS, redact_env_values
        # Only PLANGRAPH_HOST overrides host identity; preserve it on re-save.
        record.setdefault('host', os.environ.get('PLANGRAPH_HOST') or socket.gethostname())
        record.setdefault('served_model', 'unwitnessed')
        record.setdefault('served_family', 'unwitnessed')
        job = getattr(self.runner, 'jobs', {}).get(record.get('job_id'))
        if record.get('role') == 'review' and record.get('status') == 'completed':
            finish = getattr(job, 'response_finish_reason', None)
            if isinstance(finish, str) and finish and job.status == 'completed':
                record['finish_reason'] = finish
        for target in [record, *record.get('attempts', [])]:
            if not target.get('served_model') or not target.get('served_family'):
                target['served_model'] = target.get('served_model') or 'unwitnessed'
                target['served_family'] = target.get('served_family') or 'unwitnessed'
            if target['served_model'] == 'unwitnessed':
                target.setdefault('served_witness_reason', 'no authenticated harness telemetry; skipped or unobserved leg')
        if record.get('ended') is not None:
            attempted = {a['leg'].get('id') if isinstance(a.get('leg'), dict) else a.get('leg')
                         for a in record.get('attempts', [])}
            plan = record.get('plan') or {}
            for candidate in plan.get('skipped', []):
                leg = candidate.get('leg')
                if leg not in attempted:
                    record.setdefault('attempts', []).append(dict(leg=leg, status='skipped',
                        down_reason='not_served_on_host' if (candidate.get('reason') or '').split(':', 1)[0].strip() == 'not_served_on_host' else None,
                        skip_reason=candidate.get('skip_reason') or candidate.get('reason'),
                        served_model='unwitnessed', served_family='unwitnessed',
                        served_witness_reason='leg skipped before launch'))
                    attempted.add(leg)
            for leg in plan.get('legs', []):
                if leg['id'] not in attempted:
                    record.setdefault('attempts', []).append(dict(leg=leg, status='skipped',
                        skip_reason='earlier_leg_succeeded' if record.get('status') in ('completed', 'dry_run') else 'run_terminated_before_leg',
                        served_model='unwitnessed', served_family='unwitnessed',
                        served_witness_reason='leg not launched'))
        env = dict(os.environ)
        env.update(getattr(self.runner, '_child_envs', {}).get(record.get('job_id'), {}))
        def clean(value):
            if isinstance(value, str):
                return redact(redact_env_values(value, env))
            if isinstance(value, (list, tuple, set)):
                return [clean(v) for v in value]
            if isinstance(value, dict):
                return {k: v if k in IDENTIFIER_KEYS else clean(v) for k, v in value.items()}
            return value
        write_stderr_log(self._stderr_captures.setdefault(record['run_id'], {}), getattr(self.runner, 'jobs', {}), record, self._path(record['run_id']).with_name('stderr.log'), clean)
        host, item_key = record.get('host'), record.get('item_key')
        item_keys = batch_members({'item_keys': record.get('item_keys')})
        review = record.get('review')
        review_item = review.get('item_key') if record.get('run_kind') == 'native-codex' and isinstance(review, dict) else None
        review_item = review_item if valid_item(review_item) else None
        binding = (record.get('request') or {}).get('verdict_binding')
        bound_item = item_key if isinstance(binding, dict) and binding.get('key') == item_key else None
        if record.get('ended') is not None:
            terminal_reason(record, job)
        record.update(clean(record))
        if 'item_key' in record: record['item_key'] = item_key  # validated spawn identity, not a credential
        if item_keys:
            record['item_keys'] = item_keys  # validated batch identities, like item_key
        if review_item is not None:
            record['review']['item_key'] = review_item
        if bound_item is not None:
            record['request']['verdict_binding']['key'] = bound_item
        if host is not None:
            record['host'] = host   # top-level run host is an identifier (D-2960); nested 'host' keys stay redacted
        clean_attempts(record, clean)
        if record.get('status') == 'failed':
            if not record.get('exit_code'):
                record['exit_code'] = 1
            # A run that launched no spawner leg (native-codex, an external harness, a pre-launch
            # stop) carries its cause in `reason`; the unlaunched legs' skip labels say nothing.
            launched = any(a.get('status') != 'skipped' for a in record.get('attempts', []))
            record['error'] = record.get('error') or (None if launched else record.get('reason')) or '; '.join(
                a.get('skip_reason') or 'harness failed' for a in record.get('attempts', [])) or 'harness failed'
        if record.get('error'):
            record['error'] = '; '.join(p[:300] for p in clean(record['error']).split('; '))[:2000]
        if 'stderr_tail' in record:
            record['stderr_tail'] = clean(record['stderr_tail']).encode()[-4096:].decode('utf-8', errors='ignore')
        # A seat's verdict is its stdout: keep it whole (D-3226; the 4 KB tail cut a verdict's head).
        for target in [record, *record.get('attempts', [])]:
            if isinstance(target.get('stdout_tail'), str):
                target['stdout_tail'] = keep_output(clean(target['stdout_tail']))
        path = self._path(record['run_id'])
        persisted = redact(record)
        if 'item_key' in record:
            persisted['item_key'] = item_key
        if item_keys:
            persisted['item_keys'] = item_keys
        else:
            persisted.pop('item_keys', None)  # never the redaction marker
        if review_item is not None:
            persisted['review']['item_key'] = review_item
        if bound_item is not None:
            persisted['request']['verdict_binding']['key'] = bound_item
        payload = json.dumps(persisted, indent=2)
        with inbox_lock(path):
            if isinstance(record.get('plan'), dict) and not record.get('pid'):
                try:
                    stored = json.loads(read_text_retry(path, attempts=1))
                except (FileNotFoundError, ValueError):
                    stored = None
                if isinstance(stored, dict) and stored.get('status') == 'stalled_no_leg':
                    record.clear()
                    record.update(stored)
                    return False
            publish_run_record(self.state, path, payload)
        publish(path.parent, record, job)
        if record.get('ended'):
            getattr(self.runner, '_child_envs', {}).pop(record.get('job_id'), None)

    async def wait(self, run_id, timeout=None):
        if timeout is not None and timeout < 0:
            raise ValueError('timeout must be nonnegative')
        deadline = None if timeout is None else time.monotonic() + timeout
        next_refresh = 0
        while True:
            record = self.result(run_id)
            if record.get('status') == 'completed' and record.get('child_run_id'):
                run_id = record['child_run_id']
                next_refresh = 0
                continue
            if remote_native_running(record) and time.monotonic() >= next_refresh:
                remaining = None if deadline is None else max(0, deadline - time.monotonic())
                try:
                    record = await asyncio.wait_for(self.refresh_result(run_id), remaining)
                except TimeoutError:
                    raise TimeoutError('run wait timed out: ' + run_id) from None
                next_refresh = time.monotonic() + 1
            if record.get('ended') is not None and record['status'] != 'running':
                return record
            from .exit_outcome import orphaned
            gone = orphaned(record, time.time())
            if gone is not None:
                self._save(gone)
                return gone
            if deadline is not None and time.monotonic() >= deadline:
                raise TimeoutError('run wait timed out: ' + run_id)
            await asyncio.sleep(.02)

    def ps(self):
        from .stall_watchdog import read_runs
        from .exit_outcome import with_stale
        runs = [with_stale(record) for record in read_runs(self.state)]
        return {'runs': sorted(runs, key=lambda r: r.get('started', 0), reverse=True)}

    def route(self, card, role='implement', writer_families=(), review_of=None, *,
              benchmark=None, require_bench=False, repository_preview=False, dry_run=False):
        try:
            plan = self._route(card, role, writer_families, review_of,
                               benchmark=benchmark, require_bench=require_bench)
            from plangraph.planner.routing import SpawnRefused, explicit_only_skips
            if plan.error and not (repository_preview and not plan.legs):
                reason = plan_refusal_reason(plan)
                refused = SpawnRefused("\n".join([reason, *(f"skip {row['leg']}: {row['reason']}" for row in plan.skipped)]))
                # The record's error is the reason alone; the skip list is its own field.
                refused.reason, refused.skipped = reason, [dict(row) for row in plan.skipped]
                raise refused
            return replace(plan, skipped=type(plan.skipped)((*plan.skipped, *explicit_only_skips(role))), reasons=self._seat_reasons([s.family for s in plan.review_seats], plan.reasons))
        except Exception as exc:
            self.save_refusal(exc, role, card=card, dry_run=dry_run)
            raise
    def _route(self, card, role='implement', writer_families=(), review_of=None, *, benchmark=None, require_bench=False):
        from plangraph.routing_support.leg_state_flag import service_plan, SpawnRefused
        from plangraph.planner.route_policy import refuse_card_sandbox, train_delta_document
        refuse_card_sandbox(card)   # before review_of or writer-trailer reads
        families = list(writer_families)
        if review_of:
            record = self.result(review_of, attempts=SAVE_READ_ATTEMPTS)
            family = record.get('given_writer_families') or [record.get('writer_family')]
            if not any(family):
                raise SpawnRefused('writer family unavailable')
            families.extend(family)
        if role == 'review':
            from plangraph.planner.seats import head_writer_families
            families.extend(head_writer_families(card))
        delta_document = train_delta_document(card, role)
        if role == 'review' and not delta_document and not any(str(f or '').strip() for f in families):
            # No writer named = no family excluded (D-1533): fail closed.
            raise SpawnRefused('review needs a writer family (writer_families or review_of)')
        if role == 'review' and isinstance(card, dict) and 'diff_ref' in card:
            from .inline_diff import changed_paths
            paths = card.get('paths', card.get('write_set', ()))
            if isinstance(paths, (tuple, list)):
                card = dict(card, paths=(*paths, *changed_paths(card['diff_ref'])))
        from plangraph.planner.measured_down import measured_down
        from plangraph.planner.legs import leg_active, service_probe
        down = measured_down(self.state)
        extra = {}
        probe = service_probe(self)
        if probe is not None:
            extra['installed'] = probe
        plan = service_plan(self, card=card, role=role, writer_families=families, benchmark=benchmark, strict=require_bench, **extra)
        live = lambda legs: tuple(leg for leg in legs if leg_active(leg))
        ordered = witness_order(card, role, live(plan.legs), down)
        if delta_document and not plan.error:
            ordered = witness_gate_legs(card, role, ordered)
        return replace(plan, legs=ordered, review_seats=live(plan.review_seats))
    def _given_writers(self, card, role, writer_families, review_of):
        """The writer families a run record names: the caller's, the reviewed run's and, for a review, the head's."""
        families = list(writer_families)
        if review_of:
            source = self.result(review_of, attempts=SAVE_READ_ATTEMPTS)
            families += [f for f in (source.get('given_writer_families') or [source.get('writer_family')])
                         if f and f not in families]
        return with_head_writers(card, role, families)
    async def _continue_writer(self, record, output):
        from .fixer import remaining_gaps, render_fixer_brief
        gaps = remaining_gaps(output)
        reason = ('nonzero_exit' if record.get('exit_code') != 0 or record.get('status', 'completed') != 'completed' else
                  'continuation_limit' if record.get('continuation') else
                  'not_writer' if record.get('role') != 'implement' else
                  'clean_report' if not gaps else 'remaining_gaps')
        record['continuation_reason'] = reason
        if reason != 'remaining_gaps' or record.get('continuation_run_id'):
            return
        child = dict(run_id='run-' + uuid.uuid4().hex, parent_run_id=record['run_id'],
                     continuation=1, role='implement', cwd=None if record.get('run_worktree') else record['cwd'], selected_cwd=selected_checkout(self, record),
                     chosen_leg=record['chosen_leg'], started=time.time(), ended=None,
                     status='running', exit_code=None, gaps=gaps)
        record['continuation_run_id'] = child['run_id']
        annotate_item(child, {'item': record.get('item_key')}, inherit=True)
        self._save(record)
        self._save(child)
        try:
            chosen, card = child['chosen_leg'], dict(record.get('card') or {}, **({'base_decision': record['base_decision']} if 'base_decision' in record else {}))
            if not record.get('run_worktree') and not await admit_base(self, child, card): return
            worktree = await prepare_worktree(self, child, {'lane_branch': (record.get('run_worktree') or {}).get('branch')}, bool(record.get('run_worktree')), continuation=True, repo=child['selected_cwd'])
            if not await admit_base(self, child, card, launch=True): return
            from .host_ready_source import CARGO_BUILD, build_target
            token = CARGO_BUILD.set(await asyncio.to_thread(build_target, inherit=False))
            try:
                job = await self.runner.spawn(prompt=render_fixer_brief([{'text': g} for g in gaps]),
                    model_or_combo=chosen['model'], client=chosen['harness'], role=child['role'], cwd=worktree.get('cwd', child['cwd']), wake_variant='fixer',  # REMOVE-AT-R10
                    prompt_record=(self._path(child['run_id']).with_name('prompt.txt'), child, self._save))  # REMOVE-AT-R10
            finally:
                CARGO_BUILD.reset(token)
            child['job_id'] = job.job_id
            self._save(child)
            task = self.runner._tasks.get(job.job_id)
            if task: await asyncio.shield(task)
            child.update(status=job.status, exit_code=job.exit_code, stdout_tail=job.stdout)
            await self._continue_writer(child, job.stdout)
        except Exception as exc:
            child.update(status='failed', exit_code=1, error=str(exc), continuation_reason='spawn_failed')
        finally:
            child['ended'] = time.time()
            self._save(child)

    def save_refusal(self, exc, role='implement', *, card=None, placement=None, dry_run=False, **extra):
        """Persist pre-service refusals using the same record contract (``extra``: seat fields)."""
        from plangraph.planner.routing import SpawnRefused, BenchmarkError, BenchRequired
        record = dict(run_id='run-' + uuid.uuid4().hex, role=role,
                      started=time.time(), ended=time.time(),
                      status='refused' if isinstance(exc, SpawnRefused) else 'failed',
                      exit_code=3 if isinstance(exc, BenchmarkError) else 2 if isinstance(exc, SpawnRefused) else 1,
                      refusal=type(exc).__name__, error=getattr(exc, 'reason', None) or str(exc),
                      **({'skipped': exc.skipped} if getattr(exc, 'skipped', None) else {}),
                      legs=list(exc.legs) if isinstance(exc, BenchRequired) else [],
                      evidence=list(exc.gaps) if isinstance(exc, BenchRequired) else [], **extra)
        if dry_run:
            record['dry_run'] = True
        if isinstance(record['error'], str) and record['error'].startswith('base_stale:'):
            record['next_step'] = 'git fetch && git merge origin/main'
        if placement is not None: record.update(placement=placement, host=placement['host'])
        from .item_key import annotate_card_identity
        annotate_card_identity(record, card)
        from .notify import annotate_native
        try:
            annotate_item(record, card)
            annotate_native(record, card)
            self._save(record)
        except Exception as storage_error:
            import logging
            logging.getLogger(__name__).warning('refusal_save_failed: %s', type(storage_error).__name__)
            exc.add_note('Refusal record could not be persisted: ' + type(storage_error).__name__)
        vars(exc).setdefault('run_id', record['run_id'])   # callers reload this exact record, never match error text
        return record

    async def _spawn_check(self, *, card, cwd=None, dry_run=False, wait_seconds=0, _placement=None):
        """Run one model-less check card through pg-spawnd; no leg and no routing.

        The card names the sha and argv commands (or a ci_select class). The result
        keeps the exit code, tail and the receipt stamp bound to that sha, so
        ``wait``/``result`` and review seats read the same record.
        """
        from . import overflow
        from .host_ready import cargo_child_env, harness_path
        from plangraph._loaded_identity import find_host_tool
        from .item_key import annotate_item
        from .notify import annotate_native
        from plangraph.fleet_snapshot import _projection_binary
        from plangraph.planner.routing import SpawnRefused
        import subprocess
        head = card.get('sha') if isinstance(card, dict) else None
        record = dict(run_id='run-' + uuid.uuid4().hex, role='check', run_kind='check',
                      head_sha=head, status='running', exit_code=None,
                      card_hash=hashlib.sha256(json.dumps(card, sort_keys=True).encode()).hexdigest(),
                      started=time.time(), ended=None,
                      cwd=cwd or getattr(self.runner, 'default_cwd', os.getcwd()),
                      attempts=[], stdout_tail='', plan=dict(p_source='check'), base_admitted=True)
        if _placement:
            record.update(placement=_placement, host=_placement.get('host'))
        annotate_item(record, card)
        annotate_native(record, card)
        self._save(record)
        if dry_run:
            record.update(status='dry_run', dry_run=True, ended=time.time())
            self._save(record)
            return record

        def refuse(name, detail):
            # A missing prerequisite is a preflight refusal like `plangraph env check`'s.
            exc = SpawnRefused(f'check: {name}: {detail}')
            exc.check_name = name
            raise exc

        async def execute():
            try:
                if not isinstance(card, dict):
                    raise SpawnRefused('check card required')
                repo = Path(record['cwd']).resolve()
                python = await asyncio.to_thread(overflow.repo_interpreter, overflow.registry_caps(), repo)
                if not python:
                    refuse('venv', 'no interpreter in hosts registry (repos.<repo>.python)')
                try:
                    binary = _projection_binary()
                except RuntimeError:
                    refuse('cli', 'pg-spawnd is missing')
                # The same toolchain PATH and shared Cargo target a writer leg gets, so a
                # check reuses the builds of this host instead of compiling from scratch.
                env = dict(os.environ)
                env['PATH'] = harness_path(env, native_writer=True)
                env = cargo_child_env(env, pin_configured=True)
                plangraph, missing = find_host_tool('plangraph', path=env['PATH'])
                if not plangraph:
                    refuse('cli', f'plangraph is missing ({missing})')
                argv = [binary, 'check', '--repo', str(repo), '--python', python, '--plangraph', plangraph]
                timeout = float(os.environ.get('PLANGRAPH_CHECK_TIMEOUT', '0') or 0) or None
                done = await asyncio.to_thread(
                    subprocess.run, argv, input=json.dumps(card), capture_output=True,
                    text=True, encoding='utf-8', errors='replace', timeout=timeout, env=env)
                lines = [line for line in done.stdout.splitlines() if line.strip()]
                try:
                    result = json.loads(lines[-1]) if lines else None
                except ValueError:
                    result = None
                if not isinstance(result, dict) or result.get('run_kind') != 'check':
                    record.update(status='failed', exit_code=done.returncode or 1,
                                  error='check result unreadable')
                else:
                    record.update(status=result.get('status') or ('completed' if done.returncode == 0 else 'failed'),
                                  exit_code=result.get('exit_code', done.returncode),
                                  head_sha=result.get('head_sha') or head,
                                  checks=result.get('checks') or [],
                                  check_preflight=result.get('preflight'),
                                  check_stamp=result.get('stamp'),
                                  check_output_hash=result.get('output_hash'),
                                  stdout_tail=result.get('tail') or '')
                    if result.get('error'):
                        record['error'] = result['error']
                if done.stderr.strip():
                    record['check_stderr'] = done.stderr[-4000:]
            except SpawnRefused as exc:
                record.update(status='refused', exit_code=2, refusal=type(exc).__name__, error=str(exc))
                if name := getattr(exc, 'check_name', None):
                    record.update(exit_code=CHECK_PREFLIGHT_EXIT, check_preflight='failed:' + name)
            except (OSError, ValueError, subprocess.SubprocessError) as exc:
                record.update(status='failed', exit_code=1,
                              error='check run failed: ' + type(exc).__name__)
            finally:
                record['ended'] = time.time()
                self._save(record)

        task = asyncio.create_task(execute())
        self.tasks[record['run_id']] = task
        if wait_seconds is None:
            await task
        elif wait_seconds > 0:
            try:
                await asyncio.wait_for(asyncio.shield(task), wait_seconds)
            except asyncio.TimeoutError:
                pass
        return self.result(record['run_id'], attempts=SAVE_READ_ATTEMPTS)

    async def _spawn(self, card=None, prompt='', role='implement', writer_families=(),
                    review_of=None, model=None, leg=None, override_reason=None,
                    dry_run=False, wait_seconds=0, no_fallthrough=False, benchmark=None, require_bench=False, review_scope=None,
                    seats=False, _plan=None, run_worktree=False, _placement=None, cwd=None):
        from plangraph.settings import admit_review_scope
        admit_review_scope(card, role, review_scope)
        from plangraph.planner.routing import hand_picked, SpawnRefused, SpawnPlan
        from plangraph.planner.legs import REVIEW_SUBQ, mimo_pro_review, spawnable_legs
        if not card: raise ParameterRefused('spawn by card; card required')
        if role == 'check':
            return await self._spawn_check(card=card, cwd=cwd, dry_run=dry_run,
                                           wait_seconds=wait_seconds, _placement=_placement)
        from .prompt_input import workspace_review
        disposable = workspace_review(card, role)
        if 'review_archive' in card and not disposable:
            raise SpawnRefused('review archive requires a disposable repository review')
        if seats:
            return await self._spawn_seats(card=card, prompt=prompt, role=role,
                writer_families=writer_families, review_of=review_of, model=model, leg=leg,
                dry_run=dry_run, wait_seconds=wait_seconds, no_fallthrough=no_fallthrough,
                benchmark=benchmark, require_bench=require_bench, review_scope=review_scope,
                override_reason=override_reason, run_worktree=run_worktree, _placement=_placement, cwd=cwd)
        pin_down = pinned_id = None   # a pinned leg skipped before launch; the pin that launches as pinned
        if _plan is not None:
            plan = _plan
        elif model is not None or leg is not None or not card:
            # Overrides change the selected model, not the card safety contract.
            from plangraph.planner.routing import plan_spawn
            from plangraph.planner.seats import head_writer_families, writer_parts
            reviewed = ((source.get('given_writer_families') or [f for f in [source.get('writer_family')] if f]) if (source := self.result(review_of, attempts=SAVE_READ_ATTEMPTS)) else []) if review_of else []
            if role == 'review':
                from plangraph.planner.seats import head_writer_families
                reviewed = [*reviewed, *head_writer_families(card)]
            plan_spawn(card, role=role, legs=(), writer_families=[*writer_families, *reviewed])
            chosen = next((l for l in spawnable_legs() if l.id == leg), None) if leg else None
            if leg and chosen is None: raise SpawnRefused('unknown leg')
            if model and chosen and model != chosen.model: raise SpawnRefused('model and leg disagree')
            target = model if model is not None else (chosen.model if chosen else None)
            if not target: raise SpawnRefused('spawn by card; explicit model required for override')
            from .target import resolve_target
            target, resolved_leg = resolve_target(target, chosen=chosen)
            chosen = resolved_leg or chosen
            # Every refusal runs before hand_picked: a refused override leaves no audit line.
            writers = writer_parts(writer_families) if role == 'review' else set()
            if role == 'review' and not writers and not reviewed:
                raise SpawnRefused('review needs a writer family (writer_families or review_of)')
            from plangraph.planner.legs import NO_VERDICT_SEATS
            from plangraph.routing_support.liveness import require_available
            if role == 'review' and target in NO_VERDICT_SEATS:
                raise SpawnRefused('no-verdict seat model (D-3225): ' + target)
            chosen = chosen or next((l for l in spawnable_legs() if l.model == target), None)
            if chosen is None:
                from .resolver import get_catalog_models, detect_model_family
                from plangraph.planner.legs import Leg
                from plangraph.planner.legs import HARNESSES, TOOL_MODES
                row = next((r for r in get_catalog_models() if r['id'] == target), None)
                # Harness is a catalog column (SPAWNER-REGISTRY-ROUTE), never inferred.
                missing = ('catalog row' if row is None else
                           'tier' if row.get('tier') not in ('trial', 'free', 'subscription', 'paid') else
                           'harness' if row.get('harness') not in HARNESSES else
                           'context_tokens' if type(row.get('context_tokens')) is not int
                           or row['context_tokens'] <= 0 else
                           'tool_mode' if row.get('tool_mode', 'tools') not in TOOL_MODES else None)
                if missing:
                    raise SpawnRefused('override model missing registry data: ' + missing)
                context = row.get('context_tokens', 0)
                from plangraph.planner.routing import WINDOW_TOKENS
                windows = tuple(w for w, n in WINDOW_TOKENS.items() if n <= context)
                chosen = Leg('override', row['tier'], row['harness'], target,
                             detect_model_family(target), windows, context,
                             bool(row.get('trains_on_prompts', True)), roles=(role,),
                             tool_mode=row.get('tool_mode', 'tools'))
            if role == 'review' and {seat_family(chosen.family)} & writer_parts(head_writer_families(card)):
                raise SpawnRefused('excluded writer family')   # the head's own writer never reviews it
            if reviewed and writer_parts(reviewed) <= {seat_family(chosen.family)}:
                raise SpawnRefused('excluded writer family')
            # D-3084 per-part: a seat is excluded only when it covers no writer part.
            if writers and writers <= {seat_family(chosen.family)}:
                raise SpawnRefused('excluded writer family')
            from plangraph.planner.legs import refuse_foreign_pin, resolve_harness, service_probe
            installed = service_probe(self)
            refuse_foreign_pin(chosen, override_reason, installed)   # rule 3.53: a foreign-harness pin needs a reason
            if chosen.family == 'gpt' and chosen.harness == 'codex':
                choice = resolve_harness(chosen, installed)
                if choice.leg is None:
                    raise SpawnRefused('client_missing: ' + chosen.id)
                chosen = choice.leg
            if role == 'research' and card.get('web_required') and not chosen.has_web_tools:
                raise SpawnRefused('web_access_unavailable: ' + chosen.id)
            try:
                require_available(chosen, self.leg_reader, card)
            except SpawnRefused as exc:
                if no_fallthrough:
                    raise
                pin_down = str(exc)   # skipped for the route's legs below, or refused if there are none
            if role in ('implement', 'review'):
                from plangraph.planner.legs import role_leg
                from plangraph.planner.route_policy import codex_leg_effort
                chosen = codex_leg_effort(role_leg(chosen, role), card)
            if role == 'implement' and role not in chosen.roles:
                raise SpawnRefused('writer disabled (D-3828): ' + chosen.id)
            if role == 'review' and card.get('repository_review_required'):
                from plangraph.planner.route_policy import has_repository_review_tools
                if seat_family(chosen.family) in writers | writer_parts(reviewed):
                    raise SpawnRefused('excluded writer family')
                if not has_repository_review_tools(chosen):
                    raise SpawnRefused('repository_review_tools_unavailable: ' + chosen.id)
            routed = None
            if chosen.tier == 'paid' or not no_fallthrough:
                try:
                    routed = self._route(card, role, writer_families, review_of,
                        benchmark=benchmark, require_bench=require_bench)
                except SpawnRefused:
                    if chosen.tier == 'paid':
                        raise
            from plangraph.routing_support.liveness import pin_fallthrough
            # A seat-coverage error (two review families) leaves the route's legs eligible behind a pin.
            rest = pin_fallthrough(chosen, routed.legs) if routed is not None and not no_fallthrough else ()
            if pin_down and not rest:
                raise SpawnRefused(pin_down)
            if chosen.tier == 'paid':
                available = routed
                from plangraph.planner.measured_down import measured_down
                down = measured_down(self.state)
                free = [candidate.id for candidate in available.legs if candidate.tier == 'free' and candidate.id not in down]
                if override_reason is None and not free:
                    override_reason = 'No eligible free leg is up on this host'
                if not isinstance(override_reason, str) or len(override_reason.strip()) < 10:
                    raise SpawnRefused('paid pin refused; free legs up: ' + ', '.join(free) +
                        '; --override-reason required (D-4382: no free leg witnesses is a valid reason)')
                override_reason = override_reason.strip()
            hand_picked(target, card, override_reason,
                        log_path=self.state / 'spawn-overrides.jsonl', caller='spawner')
            from plangraph.planner.routing import rule_level
            try:
                effort = rule_level(card)
            except (TypeError, ValueError) as exc:
                raise SpawnRefused(str(exc)) from exc
            pinned_id = None if pin_down else chosen.id
            plan = SpawnPlan(rest if pin_down else (chosen, *rest),
                             (dict(leg=chosen.id, reason=pin_down),) if pin_down else (), 'override', (), (),
                             effort=effort, agy_quota_states=routed.agy_quota_states if routed else {})
        else:
            # The spawn wrapper owns refusal persistence; route() owns it only
            # for standalone route requests, otherwise one error is saved twice.
            plan = self._route(card, role, writer_families, review_of, benchmark=benchmark, require_bench=require_bench)
            if disposable:
                from .resolver import plan_for_launch_async
                plan = await plan_for_launch_async(replace(plan, placement=_placement or plan.placement), dry_run=dry_run)
        if plan.error or not plan.first_leg:
            refused = SpawnRefused(plan_refusal_reason(plan) if plan.error else 'no eligible leg')
            refused.reason, refused.skipped = refused.args[0], [dict(row) for row in plan.skipped]
            raise refused
        plan = replace(plan, legs=witness_gate_legs(card, role, plan.legs), placement=_placement or plan.placement)  # before run artifacts
        record = dict(run_id='run-' + uuid.uuid4().hex, card_hash=hashlib.sha256(
            json.dumps(card, sort_keys=True).encode()).hexdigest(), role=role,
            plan=plan.to_dict(), chosen_leg=asdict(plan.first_leg) if dry_run or (role == 'review' and (model is not None or leg is not None)) else None, served_model=None,
            served_family=None, writer_family=plan.first_leg.family, status='running', given_writer_families=self._given_writers(card, role, writer_families, review_of),
             started=time.time(), ended=None, attempts=[], stdout_tail='', exit_code=None, override_reason=override_reason,
            cwd=cwd or getattr(self.runner, 'default_cwd', os.getcwd()), **({'placement': _placement} if _placement else {}),
            **({'route_reason': CODEX_LIMITED} if CODEX_LIMITED in plan.reasons else {}))   # D-6652: a Sonnet writer served while Codex is limited
        if dry_run:
            record['dry_run'] = True
        if pin_down:
            record['attempts'].append(dict(leg=asdict(chosen), status='skipped', skip_reason=pin_down))
        if not (run_worktree and not dry_run) and not await admit_base(self, record, card): return self.result(record['run_id'])
        if disposable and _placement and _placement.get('host'):
            record['host'] = _placement['host']
        pack = await asyncio.to_thread(self._annotate_spawn, record, prompt, card, record['cwd'], plan, model is not None or leg is not None); annotate_item(record, card); self._save(record)  # D-3622, D-3649: one pack per spawn, off the loop
        async def execute():
            lease = None
            review_launch = {}
            try:
                if disposable and not dry_run:
                    import tempfile
                    from .prompt_input import (checkout_review, require_review_shell,
                                               review_archive_preflight, review_checkout_dirt)
                    lease = tempfile.TemporaryDirectory(prefix='review-', dir=self._path(record['run_id']).parent)
                    checkout = Path(lease.name) / 'checkout'
                    target = Path(lease.name) / 'build' / 'target'
                    target.parent.mkdir(mode=0o700)
                    diff = card.get('diff_ref') or {}
                    creating = asyncio.create_task(asyncio.to_thread(checkout_review, diff, checkout))
                    try:
                        review_head = await asyncio.shield(creating)
                    except asyncio.CancelledError:
                        await asyncio.gather(creating, return_exceptions=True)
                        raise
                    record.update(review_source=diff['repo'], review_checkout=str(checkout),
                                  review_target=str(target), head_sha=review_head)
                    if 'review_archive' in card:
                        archive = asyncio.create_task(asyncio.to_thread(review_archive_preflight,
                            checkout, diff, review_head, card['review_archive']))
                        try:
                            record['review_archive'] = await asyncio.shield(archive)
                        except asyncio.CancelledError:
                            await asyncio.gather(archive, return_exceptions=True)
                            raise
                    self._save(record)
                    review_launch['cwd'] = str(checkout)
                from .run_watchdog import leg_limits, prepare_run, terminal_record, thresholds, watchdog_reason
                from .run_watchdog_limits import review_seat_limits
                _, live_log = prepare_run(self, record, card)
                bounded_seat = disposable and not no_fallthrough and not dry_run and any(
                    slot.get('seat_group') for slot in plan.seat_coverage or ())
                spent = set()
                launched = False
                for index, chosen in enumerate(plan.legs):
                    family = seat_family(chosen.family) if bounded_seat else None
                    if family in spent:
                        continue
                    if (watchdog := leg_limits(record, thresholds(card, role=record.get('role'), leg=chosen))) is None: self._save(record); break
                    from .inline_diff import InlineDiffError, review_sonnet_diff_prompt
                    try:
                        missing_diff = not dry_run and mimo_pro_review(chosen, role) and card.get('diff_ref') is None
                        # Preserve render refusals when the host and the review material are both unavailable.
                        leg_prompt = await self._prepare_leg_prompt(prompt, card, role, chosen, pack,
                            document_review=dry_run or missing_diff or (leg is not None and chosen.id == pinned_id),
                            deadline=watchdog.get('deadline'))
                        leg_prompt = await review_sonnet_diff_prompt(leg_prompt, card, role, chosen, deadline=watchdog.get('deadline'))
                    except InlineDiffError as exc:
                        record['attempts'].append(dict(leg=asdict(chosen), status='skipped',
                            skip_reason='inline_diff_failed: ' + str(exc),
                            served_model='unwitnessed', served_family='unwitnessed',
                            served_witness_reason='leg skipped before launch'))
                        continue
                    launched = True
                    leg_prompt, writer_env = writer_launch(leg_prompt, role, chosen.model, record['run_id'])
                    record['base_admitted'] = False
                    worktree = await prepare_worktree(self, record, card, run_worktree and not dry_run and lease is None)
                    if not await admit_base(self, record, card, launch=True): return
                    if (watchdog := leg_limits(record, thresholds(card, role=record.get('role'), leg=chosen))) is None: self._save(record); break
                    if lease is not None:
                        worktree = review_launch
                        writer_env = dict(writer_env, CARGO_TARGET_DIR=record['review_target'])
                        require_review_shell(checkout, chosen, writer_env)
                        if 'review_archive' in record:
                            archive_path = card['review_archive']['archive']
                            writer_env['PLANGRAPH_REVIEW_TEST_ARCHIVE'] = archive_path
                            leg_prompt += ('\n\nThe worker verified the exact-head producer receipt and '
                                           'prebuilt nextest archive at ' + json.dumps(archive_path) +
                                           '. Use the archived tests for this review without rebuilding the candidate.\n')
                        elif chosen.tool_mode == 'tools':
                            leg_prompt += '\n\nBuild only as part of a targeted review test allowed by your tools.\n'
                        else:
                            leg_prompt += '\n\nThis review seat may not build the candidate.\n'
                    if bounded_seat:
                        watchdog = review_seat_limits(watchdog, time.time())
                    record['launching_leg'] = chosen.id  # the leg in flight, for the stall probe
                    job = await self._launch_leg(record, chosen, prompt=leg_prompt, model_or_combo=chosen.model,
                        role=role, dry_run=dry_run, client=chosen.harness, watchdog=watchdog, live_log=live_log, extra_env=writer_env, **worktree,
                        **({'missing_review_diff': True} if missing_diff else {}),
                        allow_shas=await asyncio.to_thread(allow_shas_for_run, worktree.get('cwd', record['cwd']), leg_prompt, card),
                        prompt_record=(self._path(record['run_id']).with_name('prompt.txt'), record, self._save))  # REMOVE-AT-R10
                    if record.get('reason') == 'reasoning_output_limit':
                        break
                    stop = redact(self.runner.provider_responses.get(job.job_id))
                    reason = (watchdog_reason(job) if job.status in ('stalled', 'timeout')
                              else failure_reason(job, harness=chosen.harness) if bounded_seat and job.status == 'failed'
                              else None)
                    bounded_stop = bounded_seat and bounded_review_stop(
                        job.status, job.exit_code, reason, job.events, getattr(job, 'survivors', ()), job.stdout)
                    refused = refusal_record(record, job)
                    from .exit_outcome import review_auth_required
                    auth_failed = role == 'review' and not refused and review_auth_required(self, record, chosen, job)
                    dirt = None
                    if (lease is not None and not refused and job.status != 'cancelled'
                            and not getattr(job, 'survivors', ())):
                        checking = asyncio.create_task(asyncio.to_thread(review_checkout_dirt, checkout, review_head))
                        try:
                            dirt = await asyncio.shield(checking)
                        except asyncio.CancelledError:
                            # Let Git finish reading before the lease removes the checkout.
                            await asyncio.gather(checking, return_exceptions=True)
                            raise
                        if dirt:
                            record.update(status='failed', exit_code=1, chosen_leg=None,
                                          reason='auth_required' if auth_failed else REVIEW_CHECKOUT_DIRTY,
                                          error='review checkout verification failed: ' + dirt,
                                          events=record.get('events', []) + job.events)
                    terminal = refused or dirt or terminal_record(record, job)
                    if terminal or (bounded_stop and not auth_failed):
                        if not terminal:
                            record.update(status=job.status, exit_code=job.exit_code, reason=reason,
                                          events=record.get('events', []) + job.events)
                        if getattr(job, 'survivors', ()):
                            record.update(reason='kill_incomplete', survivors=job.survivors)
                        attempt_status = job.status if not dirt and job.status in ('stalled', 'timeout') else 'failed'
                        record['attempts'].append(dict(leg=asdict(chosen), status=attempt_status, skip_reason=record['reason'],
                            served_model=job.served_model, served_family=job.served_family,
                            served_witness_reason=job.served_witness_reason,
                            stdout_tail=job.stdout, stderr_tail=job.stderr, events=job.events, provider_response=stop))
                        if bounded_stop and not refused and not dirt:
                            if self._path(record['run_id']).with_name('cancelled').exists():
                                record.update(status='cancelled', exit_code=1, reason='cancelled')
                                break
                            spent.add(family)
                            if any(seat_family(left.family) not in spent for left in plan.legs[index + 1:]):
                                record.update(status='running', exit_code=None, chosen_leg=None,
                                              stdout_tail='', stderr_tail='')
                                record.pop('reason', None)
                                record.pop('watchdog', None)
                                self._save(record)
                                continue
                        break
                    unavailable = 'auth_required' if auth_failed else fallthrough_reason(self, chosen, job, record, card=card)
                    # A pin falls through only when its leg is dead; an ordinary failure ends the run on it.
                    pin_ends = chosen.id == pinned_id and not dead_leg(job, stop)
                    if unavailable: job.status, job.exit_code = 'failed', job.exit_code or 1
                    reason = unavailable or (failure_reason(job, stop, harness=chosen.harness)
                        if job.status in ('failed', 'skipped') else None)
                    if stop and any(isinstance(slot, dict) and slot.get('seat_group')
                            and slot.get('leg') == chosen.id for slot in (plan.seat_coverage or ())):
                        reason = reason or 'provider_stop'
                    stop_status = stop.get('status') if isinstance(stop, dict) else None
                    down_token = (unavailable or '').split(':', 1)[0].strip() if (unavailable_reason(job.exit_code, job.stdout, job.stderr) or harness_limit_line(job.exit_code, job.stdout, job.stderr)) else ''
                    record['attempts'].append(dict(leg=asdict(chosen), status=job.status,
                        # Only failed/skipped attempts count; only 402/429 override unavailable.
                        down_reason=('credit_limit' if stop_status == 402 else 'usage_limit' if stop_status == 429 else
                            down_token if down_token in ('not_served_on_host', 'credit_limit', 'usage_limit') else None)
                            if job.status in ('failed', 'skipped') else None,
                        served_model=job.served_model, served_family=job.served_family,
                        served_witness_reason=job.served_witness_reason,
                        skip_reason=reason, provider_response=stop,
                        stdout_tail=job.stdout, stderr_tail=job.stderr))
                    if job.status in ('completed', 'dry_run') and not stop and not unavailable:
                        record['chosen_leg'] = asdict(chosen)
                    record.update(status=job.status, exit_code=job.exit_code if job.exit_code is not None else (0 if job.status == 'dry_run' else 1), served_model=job.served_model,
                        served_family=job.served_family, served_witness_reason=job.served_witness_reason,
                        writer_family=chosen.family if job.served_family in (None, '', 'unwitnessed') else job.served_family,
                        stdout_tail=record.get('stdout_tail', '') + job.stdout,
                        stderr_tail=record.get('stderr_tail', '') + job.stderr, events=record.get('events', []) + getattr(job, 'events', []))
                    if (card.get('required_review_pair') is True and chosen.id == REVIEW_SUBQ
                            and stop_status not in (402, 429) and down_token not in ('credit_limit', 'usage_limit')):
                        pin_ends = True  # The alternate is reserved for a cap or the bounded stop above.
                    if role == 'review' and (unavailable or (stop and chosen != plan.legs[-1])) and not (no_fallthrough or dry_run or pin_ends): record.update(status='running', exit_code=None)
                    if lease is None or record['status'] == 'running':
                        self._save(record)
                    if record.get('reason') == 'model_refusal' or (not stop and not unavailable) or no_fallthrough or dry_run or pin_ends:
                        if not dry_run and record.get('reason') != 'model_refusal':
                            await self._continue_writer(record, job.stdout)
                        break
                if role == 'review' and record['status'] == 'running': record.update(status='failed', exit_code=1)
                if not launched and record.get('status') not in ('timed_out', 'timeout'):
                    record.update(status='failed', exit_code=1, error='; '.join(
                        a['skip_reason'] for a in record['attempts']) or 'no leg launched')
            except asyncio.CancelledError:
                if lease is not None:
                    if record.get('job_id') in getattr(self.runner, 'jobs', {}):
                        await self.runner.cancel(record['job_id'])
                    record.update(status='cancelled', exit_code=1)
                raise
            except Exception as exc:
                from plangraph.planner.routing import BenchRequired, BenchmarkError, SpawnRefused
                if isinstance(exc, SpawnRefused):
                    record.update(status='refused', refusal=type(exc).__name__,
                                  exit_code=3 if isinstance(exc, BenchmarkError) else 2,
                                  evidence=list(exc.gaps) if isinstance(exc, BenchRequired) else [],
                                  legs=list(exc.legs) if isinstance(exc, BenchRequired) else [],
                                  error=str(exc))
                else:
                    record.update(status='failed', exit_code=1, error=str(exc))
            finally:
                if lease is not None:
                    try:
                        await asyncio.to_thread(lease.cleanup)
                    except OSError as exc:
                        record.update(status='failed', exit_code=1, reason='review_workspace_cleanup_failed',
                                      error=f'review workspace cleanup failed: {type(exc).__name__}')
                record['ended'] = time.time()
                terminal_reason(record)
                release_attempts(self, record)
                self._save(record)

        task = asyncio.create_task(execute())
        self.tasks[record['run_id']] = task
        if dry_run or wait_seconds is None:
            await task
        elif wait_seconds > 0:
            try:
                await asyncio.wait_for(asyncio.shield(task), wait_seconds)
            except asyncio.TimeoutError:
                pass
        return self.result(record['run_id'], attempts=SAVE_READ_ATTEMPTS)

    async def cancel(self, run_id):
        return await cancel_recorded(self, run_id)
