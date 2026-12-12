"""JSON-RPC 2.0 stdio MCP server for Plangraph Agent Spawner.

Exposes MCP tools:
  - plangraph_agent_spawn: Spawn an agent task with model/combo and risk configuration
  - plangraph_agent_status: Query status of spawned jobs
  - plangraph_agent_steer: Send steering instructions to active jobs
  - plangraph_agent_cancel: Cancel a running job
  - plangraph_agent_query_catalog: Query model catalog with filtering
  - plangraph_agent_health: Health check reporting runner, catalog, and gateway status
"""
from __future__ import annotations
from plangraph.routing_errors import ParameterRefused

import asyncio
import concurrent.futures
import copy
import json
import sys
import threading
import time
from typing import Any, Mapping

from plangraph.planner.routing import BenchRequired, BenchmarkError, SpawnRefused
from plangraph.spawner import bench_entry, leg_probe, remote_ps
from plangraph.spawner.base_fresh import run_exit_code, run_settled, settle_runs
from plangraph.spawner.clients import effective_child_base_url
from plangraph.spawner.leg_state import leg_status
from plangraph.spawner.mcp_limits import (RECEIPT_TOOLS, SourceGuard, checkout_head, encode_reply, ps_reply,
                                          publish_served, reload_spawn_sources, run_receipt, running_mcp_pids,
                                          served_report)
from plangraph.spawner.resolver import (
    DEFAULT_FALLBACK_MODELS,
    detect_model_family,
    get_catalog_models,
    is_model_available,
    resolve_review_plan,
    score_model,
)
from plangraph.spawner.risk import evaluate_risk
from plangraph.spawner.runner import JobInfo, SpawnerRunner, spawn_service
from plangraph.spawner.sessions import Sessions
from plangraph.spawner.session_tools import SESSION_TOOLS, _session_arg_errors, dispatch_session_tool

TOOLS_METADATA = [
    {'name': 'plangraph_agent_probe', 'description': 'Run bounded writer commit probes',
     'inputSchema': {'type': 'object', 'properties': {
         'leg': {'type': 'array', 'items': {'type': 'string'}},
         'all_writers': {'type': 'boolean'}, 'timeout': {'type': 'number'}, 'json': {'type': 'boolean'}}}},
    {
        "name": "plangraph_agent_spawn",
        "description": "Spawn an agent task via OmniRoute ACP gateway or dry-run",
        "inputSchema": {
            "type": "object",
            "properties": {
                "prompt": {"type": "string", "description": "The task instructions for the agent"},
                "model_or_combo": {"type": "string", "description": "Target model or combo (default 'l2-worker')"},
                "role": {"type": "string", "enum": ["implement", "review", "orchestrate", "drive", "research"], "default": "implement"},
                "risk": {"type": "string", "enum": ["low", "normal", "high", "critical"], "default": "normal"},
                "dry_run": {"type": "boolean", "description": "Plan without starting subprocess", "default": False},
                "wait_seconds": {"type": "number", "description": "Seconds to wait synchronously before returning", "default": 0.0},
            },
            "required": ["prompt"],
        },
    },
    {
        "name": "plangraph_agent_status",
        "description": "Check the status of spawned agent jobs",
        "inputSchema": {
            "type": "object",
            "properties": {
                "job_id": {"type": "string", "description": "Specific job ID to query (omit for all jobs)"},
            },
        },
    },
    {
        "name": "plangraph_agent_steer",
        "description": "Send steering instructions to an active job or native writer",
        "inputSchema": {
            "type": "object",
            "properties": {
                "job_id": {"type": "string", "description": "Target job ID"},
                "run_id": {"type": "string", "description": "Target native run ID"},
                "host": {"type": "string", "description": "Configured native run host"},
                "message": {"type": "string", "description": "Steering message or instructions"},
                "add_items": {"type": "array", "items": {"type": "string"}, "description": "Additional claimed plan-item keys"},
                "decision": {"type": "string", "description": "Routing decision for added keys"},
            },
            "required": ["message"],
            "anyOf": [{"required": ["job_id"]}, {"required": ["run_id"]}],
        },
    },
    {
        "name": "plangraph_agent_cancel",
        "description": "Cancel an active running job",
        "inputSchema": {
            "type": "object",
            "properties": {
                "job_id": {"type": "string", "description": "Target job ID to cancel"},
            },
            "required": ["job_id"],
        },
    },
    {
        "name": "plangraph_agent_query_catalog",
        "description": "Query available models in catalog with intelligence and combo filters",
        "inputSchema": {
            "type": "object",
            "properties": {
                "combo": {"type": "string", "description": "Filter by combo name (e.g. 'l2-worker')"},
                "family": {"type": "string", "description": "Filter by model family (e.g. 'mimo', 'gpt', 'claude')"},
                "min_intelligence": {"type": "number", "description": "Minimum AA Intelligence score"},
            },
        },
    },
    {
        "name": "plangraph_agent_health",
        "description": "Health check for Plangraph Agent Spawner and OmniRoute gateway connectivity",
        "inputSchema": {
            "type": "object",
            "properties": {},
        },
    },
]


# D-3244: the schema names the field route refuses without, so callers send it.
CARD_SCHEMA = {'type': 'object', 'required': ['estimate_tokens'], 'properties': {
    'stall_min': {'type': 'number', 'exclusiveMinimum': 0},
    'first_edit_min': {'type': 'number', 'exclusiveMinimum': 0},
    'cwd': {'type': 'string', 'description': 'absolute path to an existing git checkout'},
    'max_min': {'type': 'number', 'exclusiveMinimum': 0},
    'estimate_tokens': {'type': 'integer', 'minimum': 1, 'description': 'required: expected tokens of the run'},
    'web_required': {'type': 'boolean', 'description': 'research: require a harness with web search or fetch'},
    'diff_ref': {'type': 'object', 'description': 'review: {repo, base, head}; inlined for inline-only seats'}}}
for _tool in TOOLS_METADATA:
    if _tool['name'] in ('plangraph_agent_status', 'plangraph_agent_cancel'):
        _tool['inputSchema']['properties']['run_id'] = {'type': 'string'}
        _tool['inputSchema'].pop('required', None)
    if _tool['name'] == 'plangraph_agent_spawn':
        _tool['inputSchema']['required'] = ['prompt', 'card']
        _tool['inputSchema']['properties'].update({
            'card': copy.deepcopy(CARD_SCHEMA), 'override_reason': {'type': 'string'},
            'writer_families': {'type': 'array', 'items': {'type': 'string'}},
            'review_scope': {'type': 'string', 'enum': ['per-fixer', 'batch']},
            'review_of': {'type': 'string'}, 'no_fallthrough': {'type': 'boolean'},
            'seats': {'type': 'boolean', 'description': 'role review: spawn every seat route picks (per writer part); inline-only legs get card.diff_ref inlined'}})
        _tool['inputSchema']['properties']['role']['enum'] = ['implement', 'review', 'research']
        _tool['inputSchema']['properties']['model_or_combo']['description'] = 'Exceptional audited override only; requires override_reason'
TOOLS_METADATA.extend(SESSION_TOOLS)


for _verb in ('route', 'ps', 'result'):
    TOOLS_METADATA.append({'name': 'plangraph_agent_' + _verb,
        'description': 'Card-based agent ' + _verb,
        'inputSchema': {'type': 'object', 'properties': {
            'card': copy.deepcopy(CARD_SCHEMA) if _verb == 'route' else {'type': 'object'}, 'role': {'type': 'string'},
            'run_id': {'type': 'string'}, 'writer_families': {'type': 'array', 'items': {'type': 'string'}}},
            'required': ['card'] if _verb == 'route' else (['run_id'] if _verb == 'result' else [])}})

for _tool in TOOLS_METADATA:
    if _tool['name'] in RECEIPT_TOOLS:
        _tool['inputSchema']['properties']['verbose'] = {
            'type': 'boolean', 'description': 'Return the full run record'}


for _tool in TOOLS_METADATA:
    if _tool['name'] in ('plangraph_agent_route', 'plangraph_agent_spawn'):
        _tool['inputSchema']['properties'].update({
            'require_bench': {'type': 'boolean'}, 'bench_db': {'type': 'string'}})


for _tool in TOOLS_METADATA:
    if _tool['name'] == 'plangraph_agent_spawn':
        _tool['inputSchema']['properties']['leg'] = {'type': 'string', 'description': 'Registered leg reference (explicit override)'}


class CheckoutMoved(Exception):
    """The checkout changed between reading a source snapshot and installing it."""


class MCPSpawnerServer:
    """Server implementing the Model Context Protocol (MCP) JSON-RPC standard."""

    def __init__(self, runner: SpawnerRunner | None = None, *, state=None,
                 session_run=None, session_sleep=None, source_identity=None):
        self._source_guard = SourceGuard(source_identity)
        self.runner = runner or SpawnerRunner()
        self._session_run = session_run
        self._session_sleep = session_sleep
        self._build_service(state)
        # Route code of this process: the identity it was imported at, until a reload moves it.
        self._served_identity = self._source_guard.started
        self._served_head = checkout_head()
        self._reload_error = None
        self.publish_served()

    def publish_served(self):
        publish_served(self.service.state, self._served_head, self._served_identity, self._reload_error)

    def _build_service(self, state, previous=None):
        self.service = self._make_service(state, previous)

    def _make_service(self, state, previous=None):
        service = spawn_service(self.runner, state=state)
        if previous is not None:
            # Run tasks, records and stderr captures belong to the runs already started: share them.
            service.tasks = previous.tasks
            service._running_records = previous._running_records
            service._stderr_captures = previous._stderr_captures
        # An explicitly supplied default-equivalent runner is still a live path.
        from .seat_spawn import live_runner
        service.fresh_tree = live_runner(self.runner)
        return service

    def refresh_route_code(self):
        """Serve the checkout's current planner/routing code when its head moved, without a restart.

        Route and health never wait for a running job: the runner (job history) and the service's run
        tasks carry over to the new service. Modules, service, runner hooks and served sha change together
        or not at all; a failed reload keeps the previous generation and is reported by
        ``plangraph_agent_health``. The served sha is the head captured before the sources were read and
        is trusted only when the checkout did not move meanwhile; otherwise the reload runs again."""
        current = self._source_guard.identity()
        for _ in range(3):
            if current == self._served_identity:
                self._reload_error = None
                self._bind_missing_head(current)
                return
            head = checkout_head()
            outcome = self._reload_once(current)
            if outcome == 'committed':
                self._served_identity, self._served_head, self._reload_error = current, head, None
                self.publish_served()
                return
            if outcome != 'moved':
                return
            current = self._source_guard.identity()   # the checkout moved while it was read: read it again
        self._reload_error = 'checkout changed during reload'
        self.publish_served()

    def _bind_missing_head(self, identity):
        """An install whose git lookup failed serves no sha yet: fill it in once the lookup works and the
        checkout still has the identity that was installed."""
        if self._served_head:
            return
        head = checkout_head()
        if head and self._source_guard.identity() == identity:
            self._served_head = head
            self.publish_served()

    def _reload_once(self, expected):
        """One transactional reload of the snapshot of ``expected``: 'committed', 'moved' (the checkout
        changed while it was read; nothing was installed) or 'failed' (rolled back)."""
        previous, built = self.service, []
        hooks = {name: getattr(self.runner, name) for name in ('state', 'on_sample') if hasattr(self.runner, name)}

        def commit():
            if self._source_guard.identity() != expected:
                raise CheckoutMoved()
            built.append(self._make_service(previous.state, previous))
        try:
            reload_spawn_sources(globals(), commit=commit)
        except Exception as exc:
            for name, value in hooks.items():   # the candidate service had re-pointed the retained runner
                setattr(self.runner, name, value)
            if isinstance(exc, CheckoutMoved):
                return 'moved'
            self._reload_error = f'{type(exc).__name__}: {exc}'[:300]
            self.publish_served()
            return 'failed'
        self.service = built[0]
        return 'committed'

    def _sessions(self):
        """Fresh Sessions bound to the service state root (SESSION-SPAWN-MCP)."""
        import os
        return Sessions(state_root=self.service.state, run=self._session_run,
                        config_path=os.environ.get('PLANGRAPH_SESSIONS_CONFIG'),
                        sleep=self._session_sleep)

    async def _session_tool(self, name, arguments):
        return await dispatch_session_tool(self, name, arguments)

    async def call_tool(self, name: str, arguments: Mapping[str, Any]) -> dict[str, Any]:
        """Execute tool and return structured payload."""
        self._source_guard.check(name, arguments)
        if name == 'plangraph_agent_route':
            self.refresh_route_code()  # before the benchmark options: they come from the module being replaced
        if isinstance(name, str) and name.startswith('plangraph_session_'):
            return await self._session_tool(name, arguments)
        if (name == 'plangraph_agent_route' and 'leg' in arguments
                or name == 'plangraph_agent_spawn' and arguments.get('leg') in ('agy-cli', 'claude-cli')):
            raise ParameterRefused('leg selection requires the Rust pg-spawnd server')
        if name == 'plangraph_agent_probe':
            try:
                return await leg_probe.probe_many(self.runner, arguments.get('leg', ()),
                                        arguments.get('all_writers', False), arguments.get('timeout'))
            except ParameterRefused as exc:
                return {'status': 'refused', 'refusal': 'ParameterRefused', 'error': str(exc), 'exit_code': 2}
        try:
            options = bench_entry.benchmark_options(arguments.get('require_bench', False), arguments.get('bench_db')) if name in ('plangraph_agent_route', 'plangraph_agent_spawn') else {}
        except Exception as exc:
            if name in ('plangraph_agent_route', 'plangraph_agent_spawn'):
                self.service.save_refusal(exc, arguments.get('role', 'implement'), card=arguments.get('card'))
            raise
        if name == 'plangraph_agent_route':
            return self.service.route(arguments['card'], arguments.get('role', 'implement'),
                arguments.get('writer_families', ()), arguments.get('review_of'), **options).to_dict()
        if name == 'plangraph_agent_ps':
            return ps_reply(await asyncio.to_thread(remote_ps.list_runs, self.service.ps()['runs']))
        if name == 'plangraph_agent_result' or (name == 'plangraph_agent_status' and 'run_id' in arguments):
            return await self.service.refresh_result(arguments['run_id'])
        if name == 'plangraph_agent_cancel' and 'run_id' in arguments:
            return await self.service.cancel(arguments['run_id'])
        if name == "plangraph_agent_spawn":
            if 'prompt' not in arguments:
                exc = KeyError('prompt')
                self.service.save_refusal(exc, arguments.get('role', 'implement'), card=arguments.get('card'))
                raise exc
            if not arguments.get('card'):
                exc = ParameterRefused('spawn by card; card required')
                self.service.save_refusal(exc, arguments.get('role', 'implement'), card=arguments.get('card'))
                raise exc
            if arguments.get('host') is not None:
                from .run_refusal import named_spawn_refusal
                refusal = named_spawn_refusal(arguments['host'])
                if refusal is not None:
                    exc = ParameterRefused(refusal)
                    self.service.save_refusal(exc, arguments.get('role', 'implement'), card=arguments.get('card'))
                    raise exc
            native = arguments['card'].get('run_kind') == 'native-codex'
            wait = arguments.get('wait_seconds') or 0
            started = time.monotonic()
            record = await self.service.spawn(card=arguments.get('card'), prompt=arguments['prompt'],
                role=arguments.get('role', 'implement'), model=arguments.get('model_or_combo'), leg=arguments.get('leg'),
                override_reason=arguments.get('override_reason'), review_of=arguments.get('review_of'),
                writer_families=arguments.get('writer_families', ()),
                review_scope=arguments.get('review_scope'), seats=arguments.get('seats', False),
                dry_run=arguments.get('dry_run', False),
                wait_seconds=0 if native else arguments.get('wait_seconds', 0),
                no_fallthrough=arguments.get('no_fallthrough', False), **options)
            if native and wait > 0 and not arguments.get('dry_run'):
                await settle_runs(self.service, record, wait - (time.monotonic() - started))
            return record

        if name == "plangraph_agent_status":
            job_id = arguments.get("job_id")
            res = await self.runner.status(job_id=job_id)
            if hasattr(res, 'to_dict'):  # duck-typed: retained jobs keep the class they were created with
                return res.to_dict()
            if isinstance(res, list):
                return {"jobs": [j.to_dict() for j in res]}
            return res

        if name == "plangraph_agent_steer":
            if 'run_id' in arguments:
                scope = {key: arguments[key] for key in ('add_items', 'decision') if key in arguments}
                return await asyncio.to_thread(remote_ps.steer_run, self.service, arguments['run_id'],
                                               arguments['message'], arguments.get('host'), **scope)
            job_id = str(arguments["job_id"])
            message = str(arguments["message"])
            return await self.runner.steer(job_id=job_id, message=message)

        if name == "plangraph_agent_cancel":
            job_id = str(arguments["job_id"])
            return await self.runner.cancel(job_id=job_id)

        if name == "plangraph_agent_query_catalog":
            combo = arguments.get("combo")
            family = arguments.get("family")
            min_intel = arguments.get("min_intelligence")

            models = get_catalog_models()
            matched: list[dict[str, Any]] = []
            for m in models:
                m = dict(m, leg_state=leg_status(m["id"], combo=combo))
                if not is_model_available(m, lambda *a, **kw: {"state": "ok"}):
                    continue
                if combo and combo not in m.get("combos", []):
                    continue
                if family and detect_model_family(m["id"]) != family.lower():
                    continue
                if min_intel is not None and float(m.get("aa_intelligence", 0)) < float(min_intel):
                    continue
                matched.append(m)
            return {"count": len(matched), "models": matched}

        if name == "plangraph_agent_health":
            self.refresh_route_code()
            restart = self._source_guard.restart_required()
            all_models = get_catalog_models()
            active_jobs = [j for j in self.runner.jobs.values() if j.status == "running"]
            return {
                "status": "stale" if restart else "healthy",
                **({'error': restart} if restart else {}),
                "spawner_version": "2.0.0",
                # The checkout head the route code serves; spawn and probe still need a reconnect when stale.
                "served_sha": self._served_head,
                "checkout_sha": checkout_head(),
                **({'route_reload_error': self._reload_error} if self._reload_error else {}),
                "runner_jobs_total": len(self.runner.jobs),
                "active_jobs_count": len(active_jobs),
                "catalog_models_count": len(all_models),
                # The child's effective base URL, not merely the environment's:
                # a child config that already carries one keeps it (setdefault),
                # and this is the same helper build_child_env reads.
                "gateway_default_url": effective_child_base_url() or "",
            }

        raise ValueError(f"Unknown MCP tool: {name}")

    async def handle_rpc_request(self, req: Mapping[str, Any]) -> dict[str, Any]:
        """Dispatch a single JSON-RPC 2.0 request."""
        if not isinstance(req, Mapping) or req.get('jsonrpc') != '2.0' or not isinstance(req.get('method'), str) or not isinstance(req.get('params', {}), Mapping):
            return {'jsonrpc': '2.0', 'id': None, 'error': {'code': -32600, 'message': 'Invalid request'}}
        req_id = req.get("id")
        method = req.get("method")
        params = req.get("params", {})

        if method == "initialize":
            return {
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "protocolVersion": "2024-11-05",
                    "serverInfo": {"name": "plangraph-spawner", "version": "2.0.0"},
                    "capabilities": {"tools": {}},
                },
            }

        if method == "tools/list":
            return {
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {"tools": TOOLS_METADATA},
            }

        if method == "tools/call":
            tool_name = params.get("name")
            tool_args = params.get("arguments", {})
            try:
                result = await self.call_tool(tool_name, tool_args)
                native = isinstance(result, dict) and result.get('run_kind') == 'native-codex'
                if (isinstance(result, dict) and result.get('status') == 'refused'
                        and (not native or run_settled(result))):
                    exit_code = run_exit_code(result) if native else result.get('exit_code', 2)
                    return {'jsonrpc': '2.0', 'id': req_id, 'error': {
                        'code': -32602 if result.get('refusal') in ('ParameterRefused', 'BenchRequired', 'BenchDataError') else -32000, 'message': result.get('error', 'benchmark rows missing'),
                        'data': {'type': result.get('refusal', 'SpawnRefused'), 'exit_code': exit_code, 'legs': result.get('legs', []),
                                 'run_id': result.get('run_id'),
                                 **({'retry_at': result['retry_at']} if 'retry_at' in result else {})}}}
                compact = tool_name in RECEIPT_TOOLS and tool_args.get('verbose') is not True
                if compact:
                    result = run_receipt(result, self.service.state)
                text = json.dumps(result, indent=2)
                if compact and text.count('\n') >= 40:
                    text = json.dumps(result, separators=(',', ':'))
                return {
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "content": [
                            {"type": "text", "text": text}
                        ],
                        "isError": False,
                    },
                }
            except Exception as exc:
                if isinstance(exc, SpawnRefused):
                    return {'jsonrpc': '2.0', 'id': req_id, 'error': {'code': -32602 if isinstance(exc, (BenchmarkError, ParameterRefused)) else -32000, 'message': str(exc), 'data': {'type': type(exc).__name__, 'exit_code': 3 if isinstance(exc, BenchmarkError) else 2, 'legs': list(exc.legs) if isinstance(exc, BenchRequired) else []}}}
                return {
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "error": {"code": -32602 if isinstance(exc, (ValueError, KeyError, TypeError)) else -32603,
                              "message": str(exc), 'data': {'type': type(exc).__name__, 'exit_code': 1}},
                }

        return {
            "jsonrpc": "2.0",
            "id": req_id,
            "error": {"code": -32601, "message": f"Method {method} not found"},
        }


async def stdio_reply(server, line: bytes) -> str | None:
    """Handle one input line; notifications never dispatch or receive replies."""
    req = {}
    try:
        req = json.loads(line.decode('utf-8').strip())
        if isinstance(req, dict) and isinstance(req.get('method'), str) and 'id' not in req:
            return None
        resp = await server.handle_rpc_request(req)
        return encode_reply(resp)
    except (json.JSONDecodeError, UnicodeDecodeError):
        resp = {'jsonrpc': '2.0', 'id': None,
                'error': {'code': -32700, 'message': 'Parse error'}}
    except Exception as exc:
        import logging
        logging.getLogger(__name__).warning('stdio_failed: %s', type(exc).__name__)
        resp = {'jsonrpc': '2.0', 'id': req.get('id') if isinstance(req, dict) else None,
                'error': {'code': -32603, 'message': 'Internal error'}}
    return encode_reply(resp)


def _read_line(stdin) -> asyncio.Future:
    """Read one line on a daemon thread, so a blocked read never delays process exit.

    An executor thread would: asyncio.run and interpreter exit both join those.
    """
    done = concurrent.futures.Future()
    done.set_running_or_notify_cancel()

    def read() -> None:
        try:
            done.set_result(stdin.readline())
        except Exception as exc:
            done.set_exception(exc)

    threading.Thread(target=read, daemon=True, name='mcp-stdin').start()
    return asyncio.wrap_future(done)


async def keep_current(server, interval) -> None:
    """Follow the checkout head while the session is idle, so an update reaches it within ``interval``."""
    while True:
        await asyncio.sleep(interval)
        try:
            server.refresh_route_code()
        except Exception as exc:  # a failed check must not end the idle follower
            server._reload_error = f'{type(exc).__name__}: {exc}'[:300]


async def parent_departed(parent):
    """Wait for Linux to reparent a server whose client process exited."""
    import os
    while os.getppid() == parent:
        await asyncio.sleep(0.5)


async def run_stdio_server() -> None:
    """Run MCP server until standard input closes or the Linux parent exits."""
    import os

    parent = os.getppid() if sys.platform == 'linux' else None
    server = MCPSpawnerServer()
    refresher = asyncio.create_task(keep_current(server, float(os.environ.get('PLANGRAPH_MCP_RELOAD_S', '60'))))
    # A private reader lets the process exit even when the daemon thread is
    # blocked on an inherited stdin, including on Windows.
    stdin = open(sys.stdin.fileno(), 'rb', closefd=False)

    async def serve():
        while line := await _read_line(stdin):
            reply = await stdio_reply(server, line)
            if reply is not None:
                sys.stdout.write(reply + '\n')
                sys.stdout.flush()

    reader = asyncio.create_task(serve())
    watcher = asyncio.create_task(parent_departed(parent)) if parent is not None else None
    try:
        if watcher is None:
            await reader
        else:
            done, _ = await asyncio.wait({reader, watcher}, return_when=asyncio.FIRST_COMPLETED)
            for task in done:
                task.result()
    finally:
        for task in (refresher, reader, watcher):
            if task is not None:
                task.cancel()


def served_main(state=None, report=None) -> int:
    """``--served-sha``: print every live MCP session and the sha it serves.

    Exit 1 when no session is found, the process inventory is unavailable, or any session is not on the
    checkout head (an unregistered session predates the reload and cannot be verified)."""
    import os
    from pathlib import Path
    state = Path(state or os.environ.get('PLANGRAPH_SPAWN_STATE', Path(os.environ.get(
        'XDG_STATE_HOME', Path.home() / '.local/state')) / 'plangraph'))
    running = running_mcp_pids()
    rows = report if report is not None else served_report(state, running=running)
    if running is None:
        print('inventory unavailable: cannot list running sessions')
    for row in rows:
        served = (row['served_sha'] or 'unregistered')[:12]
        print(f"pid={row['pid']} served={served or 'unknown'} checkout={(row['checkout_sha'] or '')[:12]} "
              f"{'current' if row['current'] else 'STALE'}" + (f" error={row['route_reload_error']}" if row['route_reload_error'] else ''))
    return 0 if running is not None and rows and all(row['current'] for row in rows) else 1


if __name__ == "__main__":
    if '--served-sha' in sys.argv[1:]:
        raise SystemExit(served_main())
    import os
    from plangraph._loaded_identity import linux_tool_path
    os.environ['PATH'] = linux_tool_path(os.environ.get('PATH', os.defpath))
    asyncio.run(run_stdio_server())
