"""Async job pool for executing and managing spawned agents via OmniRoute ACP.

Features:
  - Async SpawnerRunner managing non-blocking agent executions
  - Tracks active jobs (spawn, status, steer, cancel)
  - Extracts served_model and served_family from response headers or output
  - OmniRoute ACP-first execution with full Windows Tailnet environment preservation
"""
from __future__ import annotations

import asyncio
import hashlib
import json
import logging
import math
import os
import re
import sqlite3  # tests patch runner.sqlite3.connect (test_opencode_served_witness)
import sys  # noqa: F401 -- compatibility: callers patch runner.sys.platform
import time
import uuid
from dataclasses import asdict, dataclass, field, replace
from pathlib import Path
from os.path import abspath as _abspath  # tests stub runner.os (test_w36_regressions)
from typing import Any, Mapping

from plangraph.spawner.clients import STDIN_PROMPT_HARNESSES, build_child_env, build_command, build_routing_envelope_headers
from plangraph.spawner.claude_env import claude_child_env, with_agent_shell
from plangraph.spawner.claude_stream import final_text, last_stop_reason, render_review_output
from plangraph.spawner.resolver import detect_model_family
from plangraph.spawner.gateway_models import record_served_witness
from plangraph.planner.legs import DEFAULT_LEGS, EXPLICIT_LEGS, mimo_pro_review, role_leg
from plangraph.spawner.winjob import WinJobApi  # re-export: tests patch runner.WinJobApi
from plangraph.routing_support import background_process_options

_KEEPER_UNCONFIGURED_WARN_S = 600
_keeper_unconfigured_last_warned = None


from .env_redact import first_reason, redact, redact_output, _redact_prompt
from .exit_outcome import failure_reason, fallthrough_reason, is_opencode, notify_leg_refused, origin_refusal, refusal_record, release_attempts, stop_on_probe_fault, terminal_reason
from .git_guard import codex_writer_dirs, prepare_worktree, writer_launch
from .base_fresh import admit_base
from . import opencode_isolation as _opencode_isolation
from .opencode_isolation import (
    _DENIED_TOOLS,
    _REVIEW_OPENCODE_ENV_ALLOW,
    _opencode_managed_dir,
)
from .proc_kill import KillIncomplete, kill_process_tree, root_identity
from . import proc_kill, env_redact
from .reap import kill_proven, reap, sample_tree, unproven_survivors
from .served_telemetry import _claude_stream_model, _opencode_served_model, extract_served_telemetry, mismatch_flag, witness_native  # re-export: tests import and patch these on runner


def _is_nt() -> bool:
    return os.name == "nt"


def _resolve_launch(exe, argv=(), *, is_nt=None):
    from .prompt_input import resolve_platform_launch
    return resolve_platform_launch(exe, argv, is_nt=_is_nt() if is_nt is None else is_nt)


def is_terminal(status):
    """Only known final run states are terminal; unknown states remain visible."""
    return status in ('completed', 'failed', 'cancelled', 'killed', 'dry_run', 'succeeded', 'timeout', 'refused', 'skipped', 'stalled_no_leg')


@dataclass
class JobInfo:
    """Execution state of a spawned agent task."""
    job_id: str
    status: str  # "running" | "completed" | "failed" | "cancelled" | "dry_run" | "needs_input"
    task_prompt: str
    model_or_combo: str
    role: str = "implement"
    risk: str = "normal"
    command: list[str] = field(default_factory=list)
    start_time: float = field(default_factory=time.time)
    writer_email: str | None = None
    end_time: float | None = None
    exit_code: int | None = None
    stdout: str = ""
    stderr: str = ""
    served_model: str | None = 'unwitnessed'
    served_family: str | None = 'unwitnessed'
    served_witness_reason: str = 'harness supplied no authenticated served-model telemetry'
    request_side_model: str | None = None
    witness_kind: str | None = None
    dry_run: bool = False
    events: list[dict] = field(default_factory=list)
    steer_messages: list[str] = field(default_factory=list)
    cwd: str | None = None
    last_activity_ts: float | None = None
    survivors: list = field(default_factory=list)   # pids that outlived the kill (kill_incomplete)
    max_request_tokens: int | None = None
    allow_shas: frozenset[str] = field(default_factory=frozenset)

    def to_dict(self) -> dict[str, Any]:
        return mismatch_flag(asdict(self))


_REVIEW_OPENCODE_ENV_ALLOW += ('OPENCODE_EXPERIMENTAL_OUTPUT_TOKEN_MAX',)


def _opencode_tools_denied(config_json, env) -> bool:
    return _opencode_isolation._opencode_tools_denied(config_json, env,
        managed_dir=_opencode_managed_dir, denied_tools=_DENIED_TOOLS,
        env_allow=_REVIEW_OPENCODE_ENV_ALLOW)


class NonceCapacity(RuntimeError):
    """All nonce slots belong to live runs."""


class SpawnerRunner:
    """Async process runner for Plangraph agent tasks."""

    identity_provider = staticmethod(root_identity)   # ownership seam: tests inject a fake provider

    def __init__(self, default_cwd: str | None = None, *, process_factory=None, tree_killer=None):
        self.default_cwd = default_cwd or os.getcwd()
        self.jobs: dict[str, JobInfo] = {}
        self.on_sample = None
        self._processes: dict[str, asyncio.subprocess.Process] = {}
        self._tasks: dict[str, asyncio.Task[Any]] = {}
        self.process_factory = process_factory or proc_kill.oom_process_factory
        self.tree_killer = tree_killer or self._own_kill
        self.platform = None   # tests inject 'nt'
        self.provider_responses = {}
        self._nonces = {}
        self._adapter_tokens = {}
        self._child_envs = {}
        self._ocdata_dirs = {}
        self._reaped_jobs = set()
        self._git_guards = {}
        self._stdin_payloads = {}

    served_witness = record_served_witness

    def provider_response(self, job_id, leg, status, body, headers, *, source=None,
                          nonce=None, adapter_token=None, account=None, combo=None, store=None):
        """Consume trusted gateway transport evidence, never free-text output.

        Public calls are restricted to trusted gateway adapters. The nonce-checked
        stderr envelope parser is the only entry point for child-supplied data.
        Exit codes alone are not evidence.
        """
        from plangraph.spawner import leg_state

        if job_id not in self.jobs:
            raise KeyError(job_id)
        if source == 'stderr_envelope':
            if not nonce or nonce != self._nonces.get(job_id):
                raise ValueError('invalid run nonce')
        elif source == 'gateway_adapter':
            if adapter_token is None or adapter_token is not self._adapter_tokens.get(job_id):
                raise ValueError('invalid adapter token')
        else:
            raise ValueError('unknown provider response source')
        target = store or leg_state
        if '/' not in leg:
            leg = 'agy/' + leg
        if status in (429, 402):
            target.record_provider_response(leg, status, body, headers, "runner:gateway-response", account=account, combo=combo)
            from plangraph.spawner.leg_state import _redact
            self.provider_responses[job_id] = redact({"status": status, "body": _redact(body), "headers": dict(headers or {})})
        elif 200 <= status < 300:
            target.record_probe_pass(leg, caller="runner:gateway-response", account=account, combo=combo)

    async def spawn(
        self,
        prompt: str,
        model_or_combo: str = "mimo/mimo-v2.6-flash",
        role: str = "implement",
        risk: str = "normal",
        headers: Mapping[str, str] | None = None,
        dry_run: bool = False,
        cwd: str | None = None,
        extra_env: Mapping[str, str | None] | None = None,
        gateway: bool = True,
        gateway_online: bool = True,
        wait_seconds: float = 0.0,
        client: str | None = None, reasoning_cap=False, chosen=None,
        watchdog=None, live_log=None, prompt_record=None, prepare_launch=False, wake_variant='initial', allow_shas=None, writable_dirs=(), missing_review_diff=False,
    ) -> JobInfo:
        """Spawn a new agent job and track its state."""
        from plangraph.planner.routing import validate_model
        from .target import launch_model, resolve_launch_target
        model_or_combo, leg = resolve_launch_target(model_or_combo, chosen=chosen, client=client)
        mimo_review = mimo_pro_review(leg := role_leg(leg, role), role)   # the leg as this role runs it
        if leg is not None:
            if client is not None and client != leg.harness:
                from plangraph.routing_errors import SpawnRefused
                raise SpawnRefused('client disagrees with leg harness: ' + leg.id)
            client = leg.harness
        validate_model(model_or_combo)
        if leg is not None and role in ('implement', 'review'):
            model_or_combo = launch_model(leg)
        # REMOVE-AT-R10: capture the final prompt before command construction.
        if prepare_launch and not dry_run:  # REMOVE-AT-R10
            raise ValueError('launch preparation requires dry run')
        prompt = _redact_prompt(prompt, redact)  # REMOVE-AT-R10
        brief_sha256 = hashlib.sha256(prompt.encode()).hexdigest() if role == 'review' and prompt_record else None
        from .prompt_input import TOOLLESS_MODES, compose  # the role header and skill are fixed repository text, never redacted
        prompt = compose(prompt, role, client, cwd, leg.id if leg is not None else None,
                         tool_mode=getattr(leg, 'tool_mode', None))
        request_bound = getattr(leg, 'max_request_tokens', None)
        if leg is not None and leg.harness == 'opencode':
            from .context_pack import bound_prompt
            from .target import effective_leg
            request_bound = (leg if prepare_launch else effective_leg(leg, role=role)).max_request_tokens
            if request_bound is not None:
                bound_prompt(prompt, request_bound)
        if not prepare_launch and prompt_record is not None:  # REMOVE-AT-R10
            from .private_io import atomic_write_private
            path, record, save = prompt_record
            if not dry_run:  # REMOVE-AT-R10
                atomic_write_private(path, prompt)
            record.update(prompt_sha256=hashlib.sha256(prompt.encode()).hexdigest(), wake_variant=wake_variant,
                          **({'review_brief_sha256': brief_sha256} if brief_sha256 is not None else {}))
            if not dry_run:  # REMOVE-AT-R10
                save(record)
        timeout = os.environ.get('PLANGRAPH_SPAWN_RUN_TIMEOUT')
        if timeout:
            try:
                seconds = float(timeout)
                if not math.isfinite(seconds) or seconds <= 0:
                    raise ValueError
            except ValueError:
                raise ValueError('invalid run timeout: PLANGRAPH_SPAWN_RUN_TIMEOUT') from None
        job_id = f"job-{uuid.uuid4().hex}"
        work_dir = cwd or self.default_cwd

        import secrets
        nonce = secrets.token_hex(32)
        if len(self._nonces) >= 4096:
            for key in list(self._nonces):
                if key not in self.jobs:
                    self._nonces.pop(key)
            finished = sorted(
                (key for key in self._nonces if key in self.jobs
                 and self.jobs[key].status != 'running'),
                key=lambda key: self.jobs[key].end_time or self.jobs[key].start_time,
            )
            for key in finished if len(self._nonces) >= 4096 else ():
                self._nonces.pop(key, None)
                if len(self._nonces) < 4096:
                    break
            if len(self._nonces) >= 4096:
                raise NonceCapacity('active run nonce capacity reached')
        envelope_headers = dict(headers or {})
        if not envelope_headers:
            envelope_headers = build_routing_envelope_headers(
                role=role,
                risk=risk,
                min_intelligence=44.0,
                required_context=32000,
            )

        envelope_headers["X-OmniRoute-Run-Nonce"] = build_routing_envelope_headers(nonce=nonce)["X-OmniRoute-Run-Nonce"]

        cmd = build_command(
            prompt=prompt,
            model_or_combo=model_or_combo,
            role=role,
            risk=risk,
            gateway=gateway,
            gateway_online=gateway_online,
            headers=envelope_headers,
            client=client, writable_dirs=codex_writer_dirs(client, role, work_dir, writable_dirs),
        )

        child_env = build_child_env(extra_env, headers=envelope_headers)
        from .host_ready import cargo_child_env, harness_path
        child_env["PATH"] = harness_path(child_env)
        review_target = (extra_env or {}).get('CARGO_TARGET_DIR') if role == 'review' else None
        # D-3505: harnesses take their project dir from an inherited $PWD over the
        # process cwd; a caller's PWD put probe commits into the caller's worktree.
        child_env['PWD'] = _abspath(work_dir)
        if cmd[0] == 'claude':   # D-3605: subscription login only; D-3649: an allowlisted env, never a scrubbed copy
            child_env = with_agent_shell(claude_child_env(child_env))
        child_env = cargo_child_env(child_env, pin_configured=True, target=review_target)
        render_reason = None
        tools_event = None
        if cmd[0] == 'opencode':
            if '--format' not in cmd:
                cmd[2:2] = ['--format', 'json']
            # Keep the response-side witness title before any positional argument.
            try:
                title_at = cmd.index('--model') + 2
            except ValueError:
                title_at = len(cmd)  # no positional exists on that path
            cmd[title_at:title_at] = ['--title', f'plangraph-{job_id}']
            from .opencode_overlay import ProviderView, prepare_gateway_env

            def validate_provider_env(env):
                nonlocal request_bound
                from .context_pack import bound_prompt
                from .target import effective_leg
                current = effective_leg(leg, role=role, view=ProviderView(env, overlaid=True)).max_request_tokens
                if current is not None:
                    request_bound = current if request_bound is None else min(current, request_bound)
                    bound_prompt(prompt, request_bound)

            child_env, render_reason = prepare_gateway_env(
                child_env, model_or_combo, validate=validate_provider_env if leg is not None else None)
            if mimo_review and render_reason is None:
                validate_provider_env(child_env)
            if render_reason is None:
                # Overlay only copies an env name through when the parent already
                # holds it; hand the child the host keys from the AutoOS keys file
                # so mimo and opencode/*-free runs can authenticate (D-2759).
                from plangraph.routing_support.host_keys import GATEWAY_KEY_ENV, add_host_keys
                add_host_keys(child_env, model_or_combo,
                    needs_gateway=GATEWAY_KEY_ENV in (child_env.get('OPENCODE_CONFIG_CONTENT') or ''))
            from .opencode_isolation import apply_review_permissions, close_config_layers, review_credential_reason
            from plangraph.planner.route_policy import opencode_repository_review
            oc_dir = self._ocdata_dirs[job_id] = close_config_layers(child_env)
            if role == 'review':
                render_reason = review_credential_reason(model_or_combo, oc_dir, child_env, render_reason)
                child_env['HOME'] = oc_dir
                xdg_config = os.path.join(oc_dir, 'config')
                os.mkdir(xdg_config, 0o700)
                child_env['XDG_CONFIG_HOME'] = xdg_config
                for name in [n for n in child_env
                             if str(n).startswith('OPENCODE_') and (n not in _REVIEW_OPENCODE_ENV_ALLOW
                                 or n == 'OPENCODE_EXPERIMENTAL_OUTPUT_TOKEN_MAX')]:
                    del child_env[name]
                apply_review_permissions(child_env, _DENIED_TOOLS,
                                         repository_tools=chosen is not None and opencode_repository_review(leg))
            if render_reason is None:
                from .opencode_answer import configure_launch_output
                render_reason = configure_launch_output(child_env, model_or_combo, role, reasoning_cap)
            try:
                cfg = json.loads(child_env.get('OPENCODE_CONFIG_CONTENT') or '{}')
                from .gateway_witness import tag_session
                tag_session(cfg, job_id)
                child_env['OPENCODE_CONFIG_CONTENT'] = json.dumps(cfg)
            except (ValueError, TypeError, AttributeError):
                pass  # An unparseable config cannot supply a session-tag witness.
            if role == 'review':
                denied = _opencode_tools_denied(child_env.get('OPENCODE_CONFIG_CONTENT') or '', child_env)
                if mimo_review and denied:
                    denied = not any(cfg.get(key) for key in ('permissions', 'agents', 'agent', 'plugins', 'tools'))
                tools_event = {'event': 'opencode_tools_denied' if denied else 'opencode_tools_not_denied'}
                if mimo_review:
                    tools_event.update(request_chars=len(prompt), max_request_tokens=request_bound)
                    if not denied:
                        render_reason = render_reason or 'opencode_tools_not_denied: MiMo inline review'
                    if missing_review_diff:
                        render_reason = render_reason or 'inline_diff_failed: no diff_ref for inline-only leg'
        else:
            child_env.pop('OPENCODE_CONFIG_CONTENT', None)
            if cmd[0] == 'agy' and (prepare_launch or not dry_run):
                from plangraph.routing_support.clients import prepare_agy_review_home
                render_reason = prepare_agy_review_home(child_env, role, model_or_combo, self._ocdata_dirs, job_id)
        try:
            if cmd[0] == 'claude' and (prepare_launch or not dry_run):
                from plangraph.routing_support.claude_seat import configure_review_tests
                tools_event = configure_review_tests(
                    cmd, child_env, leg, role, self._ocdata_dirs, job_id,
                    worktree=work_dir, review_target=review_target)
            if render_reason is None:
                self._child_envs[job_id] = child_env

            if dry_run:
                served_model = model_or_combo
                served_family = detect_model_family(model_or_combo)
                if "/" not in model_or_combo and not any(l.model == model_or_combo for l in (*DEFAULT_LEGS, *EXPLICIT_LEGS)):
                    from plangraph.spawner.resolver import get_catalog_models, catalog_row_admitted
                    combo_legs = [
                        m for m in get_catalog_models()
                        if model_or_combo in (m.get("combos") or []) and catalog_row_admitted(m)
                    ]
                    if combo_legs:
                        served_model = combo_legs[0]["id"]
                        served_family = detect_model_family(served_model)
                    else:
                        from plangraph.routing_errors import SpawnRefused
                        raise SpawnRefused('no admitted legs for combo: ' + model_or_combo)
                stdin_note = f" [stdin: {len(prompt.encode('utf-8'))} bytes]"
                job = JobInfo(
                    job_id=job_id,
                    status="dry_run",
                    task_prompt=prompt,
                    model_or_combo=model_or_combo,
                    role=role,
                    risk=risk,
                    command=cmd,
                    end_time=time.time(),
                    exit_code=0,
                    stdout=f"[dry-run] Planned command: {' '.join(cmd)}{stdin_note}",
                    served_model=served_model,
                    served_family=served_family,
                    dry_run=True,
                    cwd=work_dir,
                    max_request_tokens=request_bound,
                )
                if render_reason:
                    job.events.append({'event': 'render_refused', 'reason': render_reason})
                if tools_event:
                    job.events.append(tools_event)
                self.jobs[job_id] = job
                job.prompt_sha256 = hashlib.sha256(prompt.encode()).hexdigest()
                return job

            job = JobInfo(
                job_id=job_id,
                status="running",
                task_prompt=prompt,
                model_or_combo=model_or_combo,
                role=role,
                risk=risk,
                command=cmd,
                dry_run=False,
                cwd=work_dir,
                writer_email=child_env.get('GIT_AUTHOR_EMAIL'),
                allow_shas=frozenset(allow_shas) if allow_shas is not None else await asyncio.to_thread(env_redact.allow_shas_for_run, work_dir, prompt),
            )
            from .probe_cleanup import register
            self.jobs[job_id] = job; register(job_id)
            job.prompt_sha256 = hashlib.sha256(prompt.encode()).hexdigest()
            from .run_watchdog import thresholds, edit_signature, inline_review_limits
            job._inline_review = role == 'review' and (
                getattr(leg, 'tool_mode', None) in TOOLLESS_MODES
                or tools_event and tools_event['event'] == 'opencode_tools_denied')
            job._watchdog_limits = watchdog or thresholds(role=role)
            if job._inline_review:
                job._watchdog_limits = inline_review_limits(job._watchdog_limits, job.start_time)
            job._live_log = live_log
            job._watchdog_baseline = await asyncio.to_thread(edit_signature, work_dir) if role in ('implement', 'fix') else None
            if tools_event:
                job.events.append(tools_event)

            if render_reason:
                job.status, job.exit_code = 'failed', 1
                job.stderr, job.end_time = render_reason, time.time()
                job.events.append({'event': 'render_refused', 'reason': render_reason})
                return job

            from plangraph.routing_support.clients import CODEX_REVIEW_CLIENT_MISSING, PromptTransportError, codex_review_client, launch_stdin_payload
            from .resolver import host_skip_reason_async
            codex, missing_client = codex_review_client(cmd[0], role, job_id, env=child_env)
            unavailable = missing_client or await host_skip_reason_async(dict(model=model_or_combo, harness=cmd[0]), env=child_env)
            if unavailable:
                job.status, job.exit_code = 'failed', CODEX_REVIEW_CLIENT_MISSING if missing_client else 1
                job.stderr, job.end_time = unavailable, time.time()
                return job
            from .resolver import admitted_by_render
            if admitted_by_render(model_or_combo):  # trace a later launch failure to D-2869
                job.events.append({'event': 'admitted_by_render', 'model': model_or_combo})

            import shutil
            resolved_exe = codex or shutil.which(cmd[0], path=child_env.get("PATH")) or cmd[0]
            try:
                payload = launch_stdin_payload(cmd, prompt, resolved_exe, is_nt=_is_nt())
            except PromptTransportError as exc:
                job.status, job.exit_code, job.stderr, job.end_time = 'failed', 1, str(exc), time.time()
                return job
            resolved_exe, launch_refusal = _resolve_launch(resolved_exe, cmd[1:], is_nt=_is_nt())
            if launch_refusal:
                job.status, job.exit_code = 'failed', 1
                job.stderr, job.end_time = launch_refusal, time.time()
                return job

            if payload is not None:
                self._stdin_payloads[job_id] = payload
            self._adapter_tokens[job_id] = object()
            if role in ("implement", "fix"):
                guard = self._init_git_config_guard(work_dir)
                if guard is not None:
                    self._git_guards[job_id] = guard
                from .opencode_isolation import record_baseline
                await asyncio.to_thread(record_baseline, job, work_dir, list(self.jobs.values()))   # D-3236
            from .probe_cleanup import LocalLaunchFault, acquire_cargo_lease, fail_local_job, gate_dispatch
            try:
                from .service import claim_first_dispatch
                gate_dispatch()
                if not review_target:
                    self._cargo_leases = getattr(self, '_cargo_leases', {})
                    self._cargo_leases[job_id] = await acquire_cargo_lease(child_env.get('CARGO_TARGET_DIR'))
                gate_dispatch()
                claim_first_dispatch(prompt_record)
                process_options = background_process_options(new_session=True, platform='nt' if self._nt() else 'posix')
                gate_dispatch(enter=True)
                proc = await self.process_factory(
                    resolved_exe,
                    *cmd[1:],
                    cwd=work_dir,
                    env=child_env,
                    stdout=asyncio.subprocess.PIPE,
                    stderr=asyncio.subprocess.PIPE,
                    stdin=asyncio.subprocess.PIPE if payload is not None else asyncio.subprocess.DEVNULL,
                    **process_options,
                )
            except LocalLaunchFault as exc:
                self._adapter_tokens.pop(job_id, None)
                return fail_local_job(job, exc)
            except Exception as exc:
                self._adapter_tokens.pop(job_id, None)
                job.status = 'failed'
                job.exit_code = 1
                job.end_time = time.time()
                job.events.append({'event': 'spawn_failed', 'error': type(exc).__name__})
                raise
            self._processes[job_id] = proc
            self._nonces[job_id] = nonce
            root_pid = getattr(proc, 'pid', None)   # pid-less process objects (test fakes): nothing of ours to track or kill
            if root_pid is not None:
                self._owned = {**getattr(self, '_owned', {}), job_id: dict(pid=root_pid, pid_start=self.identity_provider(root_pid, platform='nt' if self._nt() else None), job_object=False)}
                start = self._owned[job_id]['pid_start']
                if start is not None and not self._nt():   # setsid() orphans: remember the tree while the root lives
                    self._seen = {**getattr(self, '_seen', {}), job_id: {}}
                    self._samplers = {**getattr(self, '_samplers', {}), job_id: asyncio.create_task(sample_tree(self._seen[job_id], root_pid, start))}

            # F3: kill-on-close Job Object (SPAWN-ORPHAN-REAP); fail closed if unavailable.
            if root_pid is not None and self._nt():
                self._win_jobs = getattr(self, '_win_jobs', {})
                try:
                    self.win_job_api = getattr(self, 'win_job_api', None) or WinJobApi()
                    handle = self.win_job_api.create_job()
                    try:
                        self.win_job_api.assign(handle, root_pid)
                    except Exception:
                        self.win_job_api.close(handle)
                        raise
                    self._owned[job_id]['job_object'] = self._win_jobs[job_id] = handle
                    # Descendants made before assign() are not job members: record them now, kill+verify at reap.
                    self._escapees = {**getattr(self, '_escapees', {}), job_id: proc_kill.escapees(root_pid, self.win_job_api.pids(handle) if hasattr(type(self.win_job_api), 'pids') else [])}
                    self._owned[job_id].update(job_name=getattr(self.win_job_api, 'name', None), escapees=list(self._escapees[job_id]))
                except Exception:
                    stale = self._win_jobs.pop(job_id, None)
                    if stale is not None:   # assigned but unverifiable: release the handle, the run does not start
                        try:
                            self.win_job_api.close(stale)
                        except Exception:
                            pass
                    job.events.append({'event': 'win_job_unavailable'})
                    await self._reap_process(job_id, proc)
                    job.status, job.exit_code, job.end_time = 'failed', 1, time.time()
                    job.survivors = job.survivors or [root_pid]
                    return job

            # Start background monitor
            task = asyncio.create_task(self._monitor_process(job_id, proc, model_or_combo))
            self._tasks[job_id] = task

            if wait_seconds > 0:
                try:
                    await asyncio.wait_for(asyncio.shield(task), timeout=wait_seconds)
                except asyncio.TimeoutError:
                    pass

            return self.jobs[job_id]
        finally:
            # A running monitor owns the environment until output is scrubbed.
            if job_id not in self._tasks:
                lease = getattr(self, '_cargo_leases', {}).pop(job_id, None)
                if lease is not None: lease.close()
                self._child_envs.pop(job_id, None)
                self._git_guards.pop(job_id, None)
                self._stdin_payloads.pop(job_id, None)
                oc_dir = self._ocdata_dirs.pop(job_id, None)
                if oc_dir is not None:
                    import shutil
                    shutil.rmtree(oc_dir, ignore_errors=True)
            else:
                # D-2921 F3: a monitor cancelled before its first step never
                # runs its own finally; sweep its store dir once it settles
                # (no-op when the monitor already cleaned up).
                def _sweep(_task, _self=self, _jid=job_id):
                    _oc = _self._ocdata_dirs.pop(_jid, None)
                    if _oc is not None:
                        import shutil
                        shutil.rmtree(_oc, ignore_errors=True)
                self._tasks[job_id].add_done_callback(_sweep)

    def _nt(self) -> bool:
        return self.platform == 'nt' or _is_nt()

    async def kill_recorded(self, pid, pid_start=None, job_name=None, escapees=()):
        """Cancel after a service restart: prove the recorded root by its persisted start token,
        kill its tree, verify.  Returns survivors ([] = clean); unprovable and alive = survivors."""
        plat = 'nt' if self._nt() else None
        if plat == 'nt' and type(pid_start) is int:
            from .win_recorded import kill
            return await kill(pid, pid_start, job_name, escapees)
        if pid_start is None or plat == 'nt':
            return [pid] if plat == 'nt' else unproven_survivors(pid, plat)
        return await kill_proven(self, pid, pid_start, plat=plat) or []

    async def _own_kill(self, pid, ident=None):
        """Default killer: posix signals only a group proven ours by (pid, starttime); nt kills via the Job Object."""
        if self._nt():
            return
        if ident is None:   # match on (pid, current starttime), never on pid alone
            st = proc_kill._stat(pid)
            ident = next((o['pid_start'] for o in getattr(self, '_owned', {}).values()
                          if o.get('pid') == pid and st and o.get('pid_start') == st[4]), None)
        await kill_process_tree(pid, ident=ident)

    async def _reap_process(self, job_id: str, proc: Any) -> None:
        reaped = getattr(self, '_reaped_jobs', None)
        if reaped is None:
            self._reaped_jobs = set()
            reaped = self._reaped_jobs
        if job_id in reaped:
            return
        reaped.add(job_id)
        await reap(self, job_id, proc)
        # Reap also runs when cancellation beats the monitor's first step.
        if not getattr(self.jobs[job_id], 'survivors', ()):
            lease = getattr(self, '_cargo_leases', {}).pop(job_id, None)
            if lease is not None: lease.close()

    async def _monitor_process(
        self,
        job_id: str,
        proc: asyncio.subprocess.Process,
        requested_model: str,
    ) -> None:
        """Monitor process execution until completion."""
        try:
            from .host_ready import collect_with_disk_guard
            stdout_bytes, stderr_bytes = await collect_with_disk_guard(self, job_id, proc)
            stdout_text = stdout_bytes.decode("utf-8", errors="replace")
            stderr_text = stderr_bytes.decode("utf-8", errors="replace")
            exit_code = self.jobs[job_id].exit_code if (self.jobs[job_id].status in ('stalled', 'timeout', 'cancelled')
                                                        or self.jobs[job_id].survivors
                                                        or getattr(self.jobs[job_id], 'refusal', None)) else proc.returncode
            job = self.jobs[job_id]
            stdin_failed = any(event.get('event') == 'stdin_delivery_failed' for event in job.events)
            if stdin_failed and not exit_code:
                exit_code = 1
            kept = []
            for line in stderr_text.splitlines(keepends=True):
                telemetry = proc_kill.oom_envelope(line)
                if telemetry is not None:
                    proc_kill.record_oom_envelope(job.events, telemetry)
                    extras = {k: v for k, v in telemetry.items() if k != 'plangraph_oom'}
                    if extras:
                        job.events.append(dict(event='oom_telemetry_detail', detail=redact_output(
                            env_redact.redact_env_values(json.dumps(extras), self._child_envs.get(job_id, os.environ)))))
                    continue
                kept.append(line)
                try:
                    envelope = json.loads(line)
                except (ValueError, TypeError):
                    continue
                if not isinstance(envelope, dict) or set(envelope) != {'autoos_provider_response'}:
                    continue
                response = envelope['autoos_provider_response']
                if not isinstance(response, dict) or response.get('nonce') != self._nonces.get(job_id) or not self._nonces.get(job_id):
                    job.events.append({'event': 'forged_envelope'})
                    continue
                response = {k: v for k, v in response.items() if k != 'nonce'}
                if (isinstance(response, dict) and set(response) == {'leg', 'status', 'body', 'headers'}
                        and isinstance(response['leg'], str) and response['leg']
                        and type(response['status']) is int and response['status'] in (429, 402)
                        and isinstance(response['body'], str) and response['body'].strip()
                        and isinstance(response['headers'], dict)
                        and all(isinstance(k, str) and isinstance(v, str) for k, v in response['headers'].items())):
                    self.provider_response(job_id, **response, source='stderr_envelope',
                                           nonce=self._nonces[job_id])
            stderr_text = ''.join(kept)
            if stdin_failed and not stderr_text:
                stderr_text = 'stdin_delivery_failed: pipe unavailable or closed'
            env = self._child_envs.get(job_id, os.environ)
            from .opencode_answer import answer_text, final_answer, terminated_after_answer, native_answer, record_steps
            record_steps(job, stdout_text, stderr_text, env)
            decoded, stderr_text, exit_code = native_answer(job, answer_text(stdout_text) if is_opencode(job) else stdout_text, stderr_text, exit_code)
            allow_shas = getattr(job, 'allow_shas', ())
            job.stdout = redact_output(env_redact.redact_env_values(decoded, env), allow_shas=allow_shas)
            job.stderr = redact_output(env_redact.redact_env_values(stderr_text, env), allow_shas=allow_shas)
            job.exit_code = exit_code
            job.end_time = time.time()
            if any(event.get('event') == 'inline_review_no_verdict' for event in job.events):
                job.status, job.exit_code = 'failed', 6
            elif job.status not in ('stalled', 'timeout', 'cancelled'):
                # Preserve the existing denied-review terminal verdict contract.
                tails = [text.rstrip('\r\n').splitlines()
                         for text in (stdout_text, final_answer(stdout_text, allow_unfinished=True) or '')]
                review_verdict = (
                    not stdin_failed and exit_code == 1 and is_opencode(job) and job.role == 'review'
                    and any(event.get('event') == 'opencode_tools_denied' for event in job.events)
                    and any(lines and lines[-1] in ('VERDICT: ACCEPT', 'VERDICT: REQUEST_CHANGES') for lines in tails)
                )
                job.status = 'completed' if exit_code == 0 or review_verdict else 'failed'
                if not stdin_failed and not review_verdict and terminated_after_answer(job, stdout_text, stderr_text, exit_code):
                    job.status = 'terminated_after_answer'
                    job.events.append({'event': 'terminated_after_answer'})
            if job.status == 'failed' and is_opencode(job):
                job.events.append(dict(event='harness_failed', error=failure_reason(job)))
            from .opencode_isolation import fail_unchanged_writer
            from .question_bridge import question_exit
            if not question_exit(job, {}):
                await asyncio.to_thread(fail_unchanged_writer, job, job.cwd)   # D-3236: no change = failed

            # D-2905: the child-writable store is request-side only, for an
            # exit-0 review's own store with all tools denied.
            if job.command and job.command[0] == 'opencode' and job.role == 'review':
                oc_dir = self._ocdata_dirs.get(job_id) if exit_code == 0 else None
                denied = _opencode_tools_denied(
                    env.get('OPENCODE_CONFIG_CONTENT') or '', env)
                # R2: the store read may block up to its 2s sqlite timeout on a
                # locked db; a thread keeps the monitor loop responsive.
                m = (await asyncio.to_thread(_opencode_served_model,
                                             Path(oc_dir) / 'opencode' / 'opencode.db',
                                             f'plangraph-{job_id}')
                     if oc_dir and denied else None)
                if m is not None and m == requested_model:
                    job.request_side_model = m
                    job.witness_kind = 'request-side-opencode-store'
                elif oc_dir and denied:
                    job.events.append({'event': 'opencode_witness_unavailable'})
            # The trusted response-side log is independent of child tool permissions.
            if is_opencode(job):
                from .gateway_witness import witness
                await asyncio.to_thread(witness, self, job_id, job, env)

            if job.command and job.command[0] == 'claude' and last_stop_reason(stdout_text) == 'refusal':
                answer = final_text(stdout_text)
                job.events.append(dict(event='model_refusal', stop_reason='refusal',
                                       refusal_text_chars=len(answer[0]) if answer else 0))
                job.status = 'failed'
            if job.command and job.command[0] == 'claude' and exit_code == 0:   # D-3605
                m = _claude_stream_model(stdout_text)
                if m is not None and m == requested_model:
                    job.request_side_model = m
                    job.witness_kind = 'request-side-claude-stream'
                # D-3649: the review text (VERDICT line) is the stream's final result, not the raw stream.
                await asyncio.to_thread(render_review_output, job, stdout_text,
                                        lambda text: redact_output(env_redact.redact_env_values(text, env), allow_shas=getattr(job, 'allow_shas', ())))

            await witness_native(self, job_id, job, stdout_text, requested_model)
            # Free text (even provider-like headers) is child-controlled; no adapter witness stays explicit.
            job.served_model = job.served_model or 'unwitnessed'
            job.served_family = job.served_family or 'unwitnessed'
        except asyncio.CancelledError:
            await self._reap_process(job_id, proc)
            if job_id in self.jobs:
                from .cancel_job import publish_cancel; publish_cancel(self.jobs[job_id])
                self.jobs[job_id].end_time = time.time()
        except Exception as exc:
            job = self.jobs[job_id]
            job.status = 'failed'
            job.exit_code = 1
            job.end_time = time.time()
            job.events.append({'event': 'monitor_failed', 'error': type(exc).__name__})
            logging.getLogger(__name__).exception('monitor_failed: %s', type(exc).__name__)
        finally:
            try:
                await self._reap_process(job_id, proc)
            except Exception:
                pass
            self._check_git_config_guard(job_id)
            self._git_guards.pop(job_id, None)
            self._stdin_payloads.pop(job_id, None)
            self._child_envs.pop(job_id, None)
            self._adapter_tokens.pop(job_id, None)
            self._nonces.pop(job_id, None)
            self._processes.pop(job_id, None)
            oc_dir = self._ocdata_dirs.pop(job_id, None)
            if oc_dir is not None:
                import shutil
                shutil.rmtree(oc_dir, ignore_errors=True)
            getattr(self, '_reaped_jobs', set()).discard(job_id)

    @staticmethod
    def _init_git_config_guard(work_dir):
        from .git_guard import init_guard
        return init_guard(work_dir)

    def _check_git_config_guard(self, job_id):
        from .git_guard import check_guard
        check_guard(self._git_guards.get(job_id), self.jobs.get(job_id))

    async def status(self, job_id: str | None = None) -> Any:
        """Query status of a specific job or all jobs."""
        if job_id is not None and not isinstance(job_id, str):
            from plangraph.routing_errors import ParameterRefused
            raise ParameterRefused('job_id must be a string')
        if job_id:
            if job_id not in self.jobs:
                raise KeyError(f"Job {job_id} not found")
            return self.jobs[job_id]
        return [job for job in self.jobs.values()]

    async def steer(self, job_id: str, message: str) -> dict[str, Any]:
        """Send steer instruction to an active job.

        Note: for opencode, stdin is closed after the prompt is sent, so steer
        will report ``{'ok': False, 'steered': False, 'error': 'stdin closing'}``.
        """
        if not isinstance(job_id, str):
            from plangraph.routing_errors import ParameterRefused
            raise ParameterRefused('job_id must be a string')
        if job_id not in self.jobs:
            return {'ok': False, 'steered': False, 'error': 'unknown job'}
        job = self.jobs[job_id]
        # Audit attempted instructions; success is reported separately.
        message = redact(message)
        job.steer_messages.append(message)

        proc = self._processes.get(job_id)
        if not proc or getattr(proc, 'stdin', None) is None:
            return {'ok': False, 'steered': False, 'error': 'no stdin'}
        if proc.stdin.is_closing():
            return {'ok': False, 'steered': False, 'error': 'stdin closing'}
        if proc.stdin is not None:
            try:
                proc.stdin.write((message + "\n").encode("utf-8"))
                await proc.stdin.drain()
            except (BrokenPipeError, ConnectionResetError) as exc:
                job.events.append({"event": "steer_failed", "error": type(exc).__name__})
                return {'ok': False, 'steered': False, 'error': type(exc).__name__}
            except Exception as exc:
                job.events.append({"event": "steer_failed", "error": type(exc).__name__})
                return {'ok': False, 'steered': False, 'error': type(exc).__name__}

        return {'ok': True, 'steered': True, 'error': None}

    async def cancel(self, job_id: str) -> dict[str, Any]:
        """Cancel a running job."""
        from .cancel_job import cancel_job
        return await cancel_job(self, job_id)


def spawn_service(*args, **kwargs):
    """Shared hardened dispatch for the public CLI and MCP entry points."""
    from .service import SpawnService
    from dataclasses import asdict
    from pathlib import Path

    class DispatchService(SpawnService):
        async def _continue_writer(self, record, output):
            if record.get('status') != 'needs_input':
                return await super()._continue_writer(record, output)
        def __init__(self, *args, completion_sink=None, keeper_sink=None, **kwargs):
            super().__init__(*args, **kwargs)
            from .notify import FileInbox
            self.completion_sink = completion_sink or FileInbox(self.state)
            from .notify import KeeperSink
            self.keeper_sink = keeper_sink or KeeperSink()
            self._running_records = {}
            if hasattr(self.runner, '__dict__'):
                self.runner.state = self.state  # probes share this service's run directory
                self.runner.on_sample = lambda jid: self._save(self._running_records[jid]) if jid in self._running_records else None
        async def cancel(self, run_id):   # D-3505: the leg loop of the supervisor stops on this marker
            self._path(run_id).parent.exists() and self._path(run_id).with_name('cancelled').touch()
            return await super().cancel(run_id)
        def _save(self, record, *, retry=False):
            import socket
            record.setdefault('host', os.environ.get('PLANGRAPH_HOST_NAME') or socket.gethostname())
            from .notify import completion_event, completion_recipient, CommandSink, KeeperNotConfigured, KeeperRefused, KeeperSink, settle_refusal
            job = getattr(self.runner, 'jobs', {}).get(record.get('job_id'))
            if job is not None:
                record['last_activity_ts'] = getattr(job, 'last_activity_ts', None)
                for stream in ('stdout', 'stderr'):
                    record[stream + '_tail'] = getattr(job, stream, '')
                for attempt in record.get('attempts', []):
                    if attempt.get('status') in ('failed', 'skipped') and not attempt.get('skip_reason'):
                        meta = attempt.get('leg')
                        attempt['skip_reason'] = redact(failure_reason(job, harness=meta.get('harness') if isinstance(meta, dict) else None))
            terminal = record.get('ended') is not None and record.get('status') not in ('running', 'stalled_no_leg')
            record.setdefault('wait_cmd', 'plangraph-spawn wait ' + record['run_id'])
            if not retry and super()._save(record) is False:
                return
            if terminal and 'completion' not in record:
                record['completion'] = completion_event(record, record.get('cwd') or getattr(self.runner, 'default_cwd', os.getcwd()))
                if record.get('role') == 'review' and record['completion'].get('head_sha'):
                    record.setdefault('head_sha', record['completion']['head_sha'])
                if record.get('status') == 'needs_input':
                    record['completion'].update(event='NEEDS_INPUT', question=record['question'])
                super()._save(record)
            if terminal and not origin_refusal(record):
                from .notify import deliver_verdict; deliver_verdict(self._path(record['run_id']).parent, record, self.keeper_sink)
                for recipient, sink in (('parent', self.completion_sink), ('keeper', self.keeper_sink)):
                    marker = self._path(record['run_id']).parent / (recipient + '.delivered')
                    if marker.exists():
                        continue
                    try:
                        no_keeper_item = (recipient == 'keeper' and isinstance(sink, KeeperSink)
                                          and not record['completion'].get('item'))
                        if not no_keeper_item:
                            sink.deliver(completion_recipient(recipient, record), record['completion'])
                        from .private_io import atomic_write_private
                        atomic_write_private(marker, 'not-applicable: no item\n' if no_keeper_item else 'delivered\n')
                    except KeeperRefused as refusal:
                        settle_refusal(marker, recipient, refusal)
                    except KeeperNotConfigured:
                        global _keeper_unconfigured_last_warned
                        now = time.monotonic()
                        last = _keeper_unconfigured_last_warned
                        if last is None or (now - last) >= _KEEPER_UNCONFIGURED_WARN_S:
                            _keeper_unconfigured_last_warned = now
                            logging.getLogger(__name__).warning('completion delivery skipped: keeper not configured (queued)')
                    except Exception:
                        logging.getLogger(__name__).exception('completion delivery failed: %s', recipient)
                command = os.environ.get('PLANGRAPH_SPAWN_NOTIFY_CMD')
                if command:
                    for recipient in ('parent', 'keeper'):
                        marker = self._path(record['run_id']).parent / (recipient + '.hook.delivered')
                        if not marker.exists():
                            try:
                                CommandSink(command).deliver(recipient, record['completion'])
                                from .private_io import atomic_write_private
                                atomic_write_private(marker, 'delivered\n')
                            except Exception:
                                logging.getLogger(__name__).exception('completion hook failed')
        def retry_completions(self):
            """Re-drive durable terminal records after a supervisor/bridge outage."""
            for record in self.ps()['runs']:
                recipients = ['parent', 'keeper', 'verdict'] if record.get('role') == 'review' else ['parent', 'keeper']
                markers = [r + '.delivered' for r in recipients]
                if os.environ.get('PLANGRAPH_SPAWN_NOTIFY_CMD'):
                    markers += [r + '.hook.delivered' for r in ('parent', 'keeper')]
                pending = any(not (self._path(record['run_id']).parent / m).exists() for m in markers)
                if pending and record.get('ended') is not None and record.get('status') not in ('running', 'stalled_no_leg') and not origin_refusal(record):
                    try:
                        self._save(record, retry=True)
                    except Exception:
                        logging.getLogger(__name__).exception('completion retry failed')
        def _route(self, card, role='implement', writer_families=(), review_of=None, **options):
            from . import leg_state
            original = self.leg_reader
            from .leg_probe import DispatchReader
            self.leg_reader = DispatchReader(original, leg_state.leg_status)
            try:
                return super()._route(card, role, writer_families, review_of, **options)
            finally:
                self.leg_reader = original
        async def _spawn(self, card=None, prompt='', role='implement', writer_families=(),
                        review_of=None, model=None, leg=None, override_reason=None,
                        dry_run=False, wait_seconds=0, no_fallthrough=False, benchmark=None, require_bench=False, review_scope=None,
                        seats=False, _plan=None, run_worktree=False, _placement=None, cwd=None):
            from .private_io import SAVE_READ_ATTEMPTS
            from .run_watchdog import leg_limits, terminal_status, thresholds, watchdog_reason
            from .question_bridge import rounds_exhausted
            if rounds_exhausted(self, card, role):
                from plangraph.routing_errors import SpawnRefused
                raise SpawnRefused('question_rounds_exhausted')
            from .prompt_input import workspace_review
            disposable = workspace_review(card, role)
            if seats or model is not None or leg is not None or not card or disposable:
                return await super()._spawn(
                    card=card, prompt=prompt, role=role, writer_families=writer_families,
                    review_of=review_of, model=model, leg=leg, override_reason=override_reason,
                    dry_run=dry_run, wait_seconds=wait_seconds, no_fallthrough=no_fallthrough or not (seats or disposable),
                    benchmark=benchmark, require_bench=require_bench, review_scope=review_scope,
                    seats=seats, run_worktree=run_worktree, _plan=_plan, _placement=_placement, cwd=cwd,
                )
            from plangraph.settings import admit_review_scope
            admit_review_scope(card, role, review_scope)
            # A seat run (_plan from _spawn_seats) keeps to its own legs on re-route.
            def restrict(p, tried):
                from .seat_artifact import restrict_seat_plan
                return p if _plan is None else restrict_seat_plan(p, _plan, tried)
            plan = _plan if _plan is not None else self._route(card, role, writer_families, review_of, benchmark=benchmark, require_bench=require_bench)
            from .resolver import plan_for_launch_async
            if hasattr(plan, '__dataclass_fields__'):
                plan = await plan_for_launch_async(replace(plan, placement=_placement or plan.placement), dry_run=dry_run)
            run_id = 'run-' + uuid.uuid4().hex
            record = dict(run_id=run_id, card_hash=hashlib.sha256(json.dumps(card, sort_keys=True).encode()).hexdigest(),
                role=role, plan=plan.to_dict(), chosen_leg=None, served_model=None,
                served_family=None, request_side_model=None, witness_kind=None,
                writer_family=None, status='running', started=time.time(),
                given_writer_families=self._given_writers(card, role, writer_families, review_of),
                ended=None, attempts=[], stdout_tail='', stderr_tail='', exit_code=None, cwd=cwd or getattr(self.runner, 'default_cwd', os.getcwd()), **({'placement': _placement} if _placement else {}))
            from .context_pack import annotate
            from .item_key import annotate_item
            annotate_item(record, card)
            for skipped in plan.to_dict()['skipped']:
                if any(marker in str(skipped) for marker in ('not_served_on_host', 'harness_missing')):
                    record.setdefault('skipped', []).append(skipped)
                    record['attempts'].append(dict(leg=skipped.get('leg'), status='skipped',
                        skip_reason=skipped.get('skip_reason') or skipped.get('reason')))
            if not plan.legs or plan.error:
                # A routing refusal is booked before base admission (a fetch) and the context pack.
                from plangraph.planner.seats import plan_refusal_reason
                from .item_key import annotate_refused_card
                annotate_refused_card(record, card)
                host_skips = [s for s in plan.skipped if any(marker in str(s) for marker in ('not_served_on_host', 'harness_missing'))]
                from plangraph.routing_support.liveness import provider_exhausted
                exhausted = not plan.legs and (not plan.error or provider_exhausted(plan.skipped))
                record.update(status='failed' if host_skips else 'limited' if exhausted else 'refused',
                              exit_code=1 if host_skips else 4 if exhausted else 2, ended=time.time(),
                              error='; '.join(s.get('skip_reason') or s.get('reason', '') for s in host_skips) if host_skips
                              else plan_refusal_reason(plan) if plan.error else None,
                              skipped=plan.to_dict()['skipped'], evidence=plan.to_dict()['skipped'])
                self._save(record)
                return self.result(run_id, attempts=SAVE_READ_ATTEMPTS)
            if not (run_worktree and not dry_run) and not await admit_base(self, record, card): return self.result(run_id)
            pack = await asyncio.to_thread(annotate, record, prompt, card, record['cwd'])   # D-3622: bad context refuses; big-file warnings (D-3649: built once, off the loop)
            self._save(record)
            async def execute():
                tried = set()
                current = plan
                job = None
                try:
                    limits = thresholds(card, role=role)
                    live_log = str(self._path(run_id).parent / 'live.log')
                    record['live_log'] = live_log
                    cancel_marker = self._path(run_id).with_name('cancelled')
                    def cancelled():
                        if not cancel_marker.exists():
                            return False
                        record.update(status='cancelled', exit_code=1, reason='cancelled')
                        return True

                    from .leg_probe import ProbeBudget, before_launch, route_probe_scope
                    probe_budget = ProbeBudget(started=record.get('started'))  # one budget for every leg, net of admission time spent
                    for _ in range(len(plan.legs) + 2):
                        if cancelled():
                            return
                        if (watchdog := leg_limits(record, limits)) is None:
                            self._save(record); return
                        chosen = next((l for l in current.legs if l.id not in tried), None)
                        if chosen is None or current.error:
                            break
                        tried.add(chosen.id)
                        # The MiMo launch checks the complete inline payload before its host probe.
                        probe_skip = None if mimo_pro_review(chosen, role) else await before_launch(
                            self.runner, chosen, role, dry_run, probe_budget, **route_probe_scope(current, chosen))
                        if stop_on_probe_fault(record, chosen, probe_skip):
                            return
                        if probe_skip:
                            record['attempts'].append(dict(leg=asdict(chosen), status='skipped', skip_reason=probe_skip))
                            self._save(record)
                            if no_fallthrough:
                                break
                            continue
                        from .inline_diff import InlineDiffError, review_sonnet_diff_prompt
                        try:
                            leg_prompt = await self._prepare_leg_prompt(prompt, card, role, chosen, pack, document_review=leg is not None or dry_run, deadline=watchdog.get('deadline'))
                            leg_prompt = await review_sonnet_diff_prompt(leg_prompt, card, role, chosen, deadline=watchdog.get('deadline'))
                        except InlineDiffError as exc:
                            record['attempts'].append(dict(leg=asdict(chosen), status='skipped',
                                skip_reason='inline_diff_failed: ' + redact(str(exc))))
                            continue
                        leg_prompt, writer_env = writer_launch(leg_prompt, role, chosen.model, run_id)
                        record['base_admitted'] = False; worktree = await prepare_worktree(self, record, card, run_worktree and not dry_run)
                        if not await admit_base(self, record, card, launch=True): return
                        if (watchdog := leg_limits(record, limits)) is None:
                            self._save(record); return
                        allow_shas = await asyncio.to_thread(
                            env_redact.allow_shas_for_run, worktree.get('cwd', record['cwd']), leg_prompt, card)
                        if cancelled():
                            return
                        job = await self._launch_leg(record, chosen, routed=True, prompt=leg_prompt, model_or_combo=chosen.model,
                            role=role, dry_run=dry_run, client=chosen.harness, watchdog=watchdog, live_log=live_log, extra_env=writer_env, **worktree,
                            allow_shas=allow_shas,
                            prompt_record=(self._path(run_id).with_name('prompt.txt'), record, self._save))  # REMOVE-AT-R10
                        if record.get('reason') == 'reasoning_output_limit':
                            return
                        if job.survivors:   # kill_incomplete: terminal, no fall-through leg, no second writer
                            record['attempts'].append(dict(leg=asdict(chosen), status='failed', skip_reason='kill_incomplete'))
                            record.update(status='failed', exit_code=1, reason='kill_incomplete', survivors=job.survivors,
                                events=record.get('events', []) + job.events)
                            return
                        if cancel_marker.exists():   # a CLI cancel from
                            job.status = 'cancelled'   # another process ends the run, never a fall-through leg
                        stop = redact(self.runner.provider_responses.get(job.job_id))
                        if job.status in ('stalled', 'timeout', 'cancelled'):   # Q14, Q15/M16: terminal, with its attempt row
                            record['attempts'].append(dict(leg=asdict(chosen), status=job.status, skip_reason=watchdog_reason(job),
                                served_model=job.served_model or 'unwitnessed', served_family=job.served_family or 'unwitnessed'))
                            record.update(status=terminal_status(job.status, role), exit_code=1 if job.exit_code is None else job.exit_code, reason=watchdog_reason(job),
                                watchdog=next((e for e in job.events if e['event'].startswith('watchdog_')), None),
                                events=record.get('events', []) + job.events)   # D-3649: keep annotate()'s events
                            return
                        if refusal_record(record, job):   # no booking, reroute, or writer continuation
                            record['attempts'].append(dict(leg=asdict(chosen), status='failed', skip_reason=record['reason'],
                                stdout_tail=job.stdout, stderr_tail=job.stderr, provider_response=stop,
                                **({'local_fault': record['local_fault']} if 'local_fault' in record else {})))
                            return
                        reason = None
                        unavailable = fallthrough_reason(self, chosen, job, record, card=card)
                        if unavailable:
                            job.status = 'failed'
                            job.exit_code = job.exit_code or 1
                        if job.status in ('failed', 'skipped'):
                            reason = redact(failure_reason(job, stop, harness=chosen.harness))
                        if unavailable:
                            reason = redact(unavailable)
                        record['attempts'].append(dict(leg=asdict(chosen), status=job.status,
                            served_model=job.served_model, served_family=job.served_family,
                            served_witness_reason=job.served_witness_reason,
                            request_side_model=job.request_side_model, witness_kind=job.witness_kind,
                            skip_reason=reason or ('provider_stop' if stop else None), provider_response=stop,
                            stdout_tail=job.stdout, stderr_tail=job.stderr, finish_reason=getattr(job, 'response_finish_reason', None)))
                        if stop and not unavailable and job.status != 'cancelled':
                            notify_leg_refused(self, record, chosen, reason or 'provider_stop')
                        if job.status in ('completed', 'dry_run', 'terminated_after_answer') and not unavailable and not stop:
                            record['chosen_leg'] = asdict(chosen)
                        record.update(status=job.status, exit_code=job.exit_code if job.exit_code is not None else (0 if job.status == 'dry_run' else 1), served_model=job.served_model,
                            served_family=job.served_family, served_witness_reason=job.served_witness_reason,
                            request_side_model=job.request_side_model, witness_kind=job.witness_kind,
                            served_model_mismatch=any(e.get('event') == 'served_model_mismatch' for e in (getattr(job, 'events', None) or [])),
                            writer_family=chosen.family if job.served_family in (None, '', 'unwitnessed') else job.served_family,
                            stdout_tail=record.get('stdout_tail', '') + job.stdout,
                            stderr_tail=record.get('stderr_tail', '') + job.stderr,
                            events=record.get('events', []) + getattr(job, 'events', []))
                        if job.status == 'needs_input' or (not stop and not unavailable) or no_fallthrough or dry_run:
                            if not dry_run and job.status != 'needs_input':
                                await self._continue_writer(record, job.stdout)
                            return
                        if role == 'review': record.update(status='running', exit_code=None)
                        self._save(record)
                        current = plan if unavailable else self._route(card, role, writer_families, review_of, benchmark=benchmark, require_bench=require_bench)
                        if hasattr(current, '__dataclass_fields__'):
                            current = restrict(await plan_for_launch_async(replace(current, placement=_placement or current.placement), dry_run=dry_run), tried)
                        for skipped in current.to_dict()['skipped']:
                            if any(marker in str(skipped) for marker in ('not_served_on_host', 'harness_missing')) and skipped not in record.setdefault('skipped', []):
                                record['skipped'].append(skipped)
                                record['attempts'].append(dict(leg=skipped.get('leg'), status='skipped',
                                    skip_reason=skipped.get('skip_reason') or skipped.get('reason')))
                        record['plan'] = current.to_dict()
                    else:
                        record.update(status='failed', exit_code=1, error='attempt iteration limit exceeded')
                        return
                    if not any(a.get('status') != 'skipped' for a in record['attempts']):
                        record.update(status='failed', exit_code=1, error='; '.join(
                            a['skip_reason'] for a in record['attempts'] if a.get('skip_reason')) or 'no leg launched')
                    elif any(a.get('skip_reason') and any(m in a['skip_reason'].lower() for m in ('model unavailable', 'not served', 'unknown model', 'not_served_on_host', 'harness_missing')) for a in record['attempts']):
                        record.update(status='failed', exit_code=1,
                            error='; '.join(a['skip_reason'] for a in record['attempts'] if a.get('skip_reason')))
                    elif record['attempts'] and all(l.id in tried for l in current.legs) and current.legs:
                        record.update(status='failed', exit_code=1,
                            error='router repeated exhausted legs')
                    else:
                        record.update(status='limited', exit_code=4, evidence=current.to_dict()['skipped'])
                except Exception as exc:
                    from plangraph.planner.routing import BenchRequired, BenchmarkError, SpawnRefused
                    if isinstance(exc, SpawnRefused):
                        record.update(status='refused', exit_code=3 if isinstance(exc, BenchmarkError) else 2,
                                      refusal=type(exc).__name__, error=redact(str(exc)),
                                      evidence=list(exc.gaps) if isinstance(exc, BenchRequired) else [],
                                      legs=list(exc.legs) if isinstance(exc, BenchRequired) else [])
                        return
                    record.update(status='failed', exit_code=1, error=redact(str(exc)))
                finally:
                    if record['status'] == 'running' and record.get('job_id') in self.runner.jobs and self.runner.jobs[record['job_id']].survivors:
                        record.update(status='failed', exit_code=1, reason='kill_incomplete', survivors=self.runner.jobs[record['job_id']].survivors)
                    elif record['status'] == 'running':
                        record.update(status='cancelled', exit_code=1)
                    record['ended'] = time.time()
                    terminal_reason(record, job)
                    release_attempts(self, record)
                    self._save(record)
            task = asyncio.create_task(execute())
            self.tasks[run_id] = task
            if dry_run or wait_seconds is None:
                await task
            elif wait_seconds > 0:
                try:
                    await asyncio.wait_for(asyncio.shield(task), wait_seconds)
                except asyncio.TimeoutError:
                    pass
            return self.result(run_id, attempts=SAVE_READ_ATTEMPTS)
    return DispatchService(*args, **kwargs)
