"""Launch-boundary reasoning retries, terminal records, and cancellation guards."""
import asyncio
import json
from types import SimpleNamespace

import pytest

from plangraph.spawner.seat_spawn import SeatSpawnMixin


@pytest.fixture
def launch_leg_case(tmp_path):
    """Observe the shared launch boundary independently of caller final saves."""
    from plangraph.planner.legs import DEFAULT_LEGS
    from plangraph.spawner.runner import JobInfo

    chosen = next(l for l in DEFAULT_LEGS if l.id == 'mimo-v2.6-flash')
    jobs = [JobInfo(name, 'failed', 'review', chosen.model, role='review', exit_code=1,
                   events=[dict(event='opencode_reasoning_exhausted', cap_available=True)])
            for name in ('first', 'second')]
    calls = []
    seat = SeatSpawnMixin()
    seat.runner = SimpleNamespace(_processes={}, _tasks={}, _owned={}, default_cwd=str(tmp_path))
    seat._running_records = {}
    seat._path = lambda run_id: tmp_path / 'record.json'
    seat._save = lambda record: seat._path(record['run_id']).write_text(json.dumps(record))
    record = dict(run_id='run-test', role='review', status='running', started=100,
                  attempts=[], events=[], writer_family='original', given_writer_families=['gpt'])

    async def spawn(**options):
        job = jobs[len(calls)]
        calls.append(options)
        return job

    seat.runner.spawn = spawn
    return seat, record, chosen, jobs, calls


@pytest.mark.parametrize('scenario', ['no-cap', 'already-retried', 'twice', 'render-refused'])
def test_reasoning_terminal_saved_at_launch_boundary(launch_leg_case, monkeypatch, scenario):
    seat, record, chosen, jobs, calls = launch_leg_case
    monkeypatch.setattr('plangraph.spawner.seat_spawn.time', SimpleNamespace(time=lambda: 101))
    if scenario == 'no-cap':
        jobs[0].events[0]['cap_available'] = False
    if scenario == 'already-retried':
        record['reasoning_retry'] = 1
    if scenario == 'render-refused':
        jobs[1].events = [dict(event='render_refused', reason='reasoning_output_limit: unavailable')]
    job = asyncio.run(seat._launch_leg(record, chosen, prompt_record=None, watchdog={'max_s': 100}))
    saved = json.loads(seat._path(record['run_id']).read_text())
    assert saved['status'] == job.status == 'failed'
    assert saved['reason'] == 'reasoning_output_limit' and saved['exit_code'] != 0
    assert len(saved['attempts']) == len(calls) == (2 if scenario in ('twice', 'render-refused') else 1)
    assert all(a['events'] for a in saved['attempts'])
    assert saved['events'][-1] == {'event': 'reasoning_output_limit'}


@pytest.mark.parametrize('remaining', [0, 0.01, 30, 30.01])
def test_reasoning_retry_needs_useful_budget(launch_leg_case, monkeypatch, remaining):
    seat, record, chosen, jobs, calls = launch_leg_case
    monkeypatch.setattr('plangraph.spawner.seat_spawn.time',
                        SimpleNamespace(time=lambda: 200 - remaining))
    asyncio.run(seat._launch_leg(record, chosen, prompt_record=None, watchdog={'max_s': 100, 'hard_max': True}))
    assert len(calls) == (2 if remaining > 30 else 1)
    if remaining > 30:
        assert calls[1]['watchdog'] == {'max_s': pytest.approx(remaining), 'hard_max': True}


@pytest.mark.parametrize('guard', ['timeout', 'timed_out', 'stalled', 'cancelled', 'watchdog'])
def test_reasoning_retry_respects_late_terminal_mapping(launch_leg_case, monkeypatch, guard):
    seat, record, chosen, jobs, calls = launch_leg_case
    monkeypatch.setattr('plangraph.spawner.seat_spawn.time', SimpleNamespace(time=lambda: 101))
    if guard == 'watchdog':
        jobs[0].events.append(dict(event='watchdog_timeout', rule='max'))
    else:
        record.update(status=guard, reason=guard)
    asyncio.run(seat._launch_leg(record, chosen, prompt_record=None, watchdog={'max_s': 100}))
    assert len(calls) == 1 and record.get('reason') != 'reasoning_output_limit'


@pytest.mark.parametrize('guard', ['cancelled', 'timed_out', 'kill_incomplete'])
def test_retry_render_refusal_cannot_override_terminal_guard(launch_leg_case, monkeypatch, guard):
    seat, record, chosen, jobs, calls = launch_leg_case
    monkeypatch.setattr('plangraph.spawner.seat_spawn.time', SimpleNamespace(time=lambda: 101))
    jobs[1].events = [dict(event='render_refused', reason='reasoning_output_limit: unavailable')]
    original = seat.runner.spawn

    async def spawn(**options):
        job = await original(**options)
        if options.get('reasoning_cap'):
            if guard == 'cancelled':
                seat._path(record['run_id']).with_name('cancelled').touch()
            elif guard == 'kill_incomplete':
                job.survivors = [123]
            else:
                record.update(status=guard, reason=guard)
        return job

    seat.runner.spawn = spawn
    asyncio.run(seat._launch_leg(record, chosen, prompt_record=None, watchdog={'max_s': 100}))
    assert len(calls) == 2 and record.get('reason') != 'reasoning_output_limit'


@pytest.mark.parametrize('exhausted', [False, True])
def test_cancel_marker_only_changes_exhausted_leg(launch_leg_case, exhausted):
    seat, record, chosen, jobs, calls = launch_leg_case
    if not exhausted:
        jobs[0].events = []
    seat._path(record['run_id']).with_name('cancelled').touch()
    job = asyncio.run(seat._launch_leg(record, chosen, prompt_record=None))
    assert job.status == ('cancelled' if exhausted else 'failed')
    assert len(calls) == 1 and record.get('reason') != 'reasoning_output_limit'


def test_normal_base_launch_keeps_original_schema(launch_leg_case):
    seat, record, chosen, jobs, calls = launch_leg_case
    record['role'], jobs[0].events = 'orchestrate', []
    seat.runner._owned['first'] = dict(pid=1, pid_start=2, job_object=True,
                                     job_name='owned', escapees=[], extra_owned='private')
    before = dict(record)
    asyncio.run(seat._launch_leg(record, chosen, prompt_record=None))
    stamped = {key: record[key] for key in ('harness', 'harness_version', 'harness_fallback', 'host')}
    assert stamped['harness'] == chosen.harness   # the launch writes the harness fields (HARNESS-RECORDED-PER-RUN)
    assert record == dict(before, job_id='first', pid=None, pid_start=2, job_name='owned',
                          escapees=[], cwd=seat.runner.default_cwd, **stamped)


@pytest.mark.parametrize('cancel', ['outer', 'inner'])
def test_base_launch_preserves_shield_cancellation(launch_leg_case, cancel):
    seat, record, chosen, jobs, calls = launch_leg_case
    record['role'], jobs[0].events = 'orchestrate', []

    async def run():
        entered, release = asyncio.Event(), asyncio.Event()

        async def monitor():
            entered.set()
            await release.wait()

        task = seat.runner._tasks['first'] = asyncio.create_task(monitor())
        launch = asyncio.create_task(seat._launch_leg(record, chosen, prompt_record=None))
        await entered.wait()
        # A save means launch has reached the monitor await, without timing sleeps.
        while not seat._path(record['run_id']).exists():
            await asyncio.sleep(0)
        (launch if cancel == 'outer' else task).cancel()
        try:
            with pytest.raises(asyncio.CancelledError):
                await asyncio.wait_for(launch, 1)
            if cancel == 'outer':
                assert not task.done()
        finally:
            release.set()
            await asyncio.gather(task, launch, return_exceptions=True)

    asyncio.run(run())


@pytest.mark.parametrize('writer', ['codex', 'cx-gpt-6.2-sol', 'gpt'])
def test_review_launch_sends_resolved_author_family(launch_leg_case, writer):
    seat, record, chosen, jobs, calls = launch_leg_case
    record['given_writer_families'] = [writer]
    asyncio.run(seat._launch_leg(record, chosen, prompt_record=None))
    for call in calls:
        assert call['headers']['X-OmniRoute-Author-Model'] == 'gpt'
        assert call['headers']['X-OmniRoute-Exclude-Family'] == 'gpt'
        assert call['headers']['X-OmniRoute-Task-Role'] == 'review'


def test_review_launch_refuses_placeholder_author(launch_leg_case):
    from plangraph.routing_errors import SpawnRefused
    seat, record, chosen, jobs, calls = launch_leg_case
    record['given_writer_families'] = ['author']
    with pytest.raises(SpawnRefused, match='unknown writer family.*accepted names:'):
        asyncio.run(seat._launch_leg(record, chosen, prompt_record=None))
    assert calls == []


_DIRTY_REVIEW_OUTCOMES = ('moved_head', 'attached_branch', 'unstaged_file', 'staged_file',
                          'untracked_file', 'unreadable_checkout', 'dirty_fallthrough')
_PREFLIGHT_REFUSALS = {
    'shell_missing': 'review shell unavailable',
    'archive_zero': 'positive replay',
    'archive_wrong_tree': 'exact checkout',
    'archive_wrong_digest': 'digest or size mismatch',
    'archive_wrong_selector': 'selection mismatch',
    'archive_unrelated_base': 'not an ancestor',
    'archive_link': 'archive evidence unavailable',
}


@pytest.mark.parametrize('outcome', [
    'completed', 'sonnet_completed', 'launch_failed', 'cancelled', 'ordinary_review', 'orchestration_only',
    'disk_low', 'memory_low', 'clean_fallthrough', 'auth_dirty', 'agy_auth_dirty',
    'auth_clean', 'auth_mention_dirty', *_DIRTY_REVIEW_OUTCOMES,
    'archive_verified', *_PREFLIGHT_REFUSALS,
])
def test_worker_review_releases_exact_checkout_and_build_target(tmp_path, monkeypatch, outcome):
    from pathlib import Path
    import hashlib
    import subprocess
    from plangraph.planner.legs import DEFAULT_LEGS, EXPLICIT_LEGS, REVIEW_SONNET
    from plangraph.planner.routing import SpawnPlan
    from plangraph.spawner import host_ready, overflow, seat_spawn
    from plangraph.spawner.notify import completion_event
    from plangraph.spawner.prompt_input import checkout_env
    from plangraph.spawner.runner import JobInfo
    from plangraph.spawner.runner import spawn_service

    receiver = tmp_path / 'receiver'
    receiver.mkdir()

    def git(*args, cwd=receiver):
        return subprocess.check_output(['git', '-C', str(cwd), *args],
                                       env=checkout_env(), text=True).strip()

    git('init', '-qb', 'main')
    identity = ('-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid')
    git(*identity, 'commit', '--allow-empty', '-qm', 'base')
    base = git('rev-parse', 'HEAD')
    git('checkout', '--detach', base)
    (receiver / 'source').write_text('head')
    git('add', 'source')
    git(*identity, 'commit', '-qm', 'head')
    head = git('rev-parse', 'HEAD')
    tree = git('rev-parse', 'HEAD^{tree}')
    git('checkout', '--detach', base)
    assert not (receiver / 'source').exists()
    review_base = base
    if outcome == 'archive_unrelated_base':
        git('checkout', '-q', '--orphan', 'unrelated')
        git(*identity, 'commit', '--allow-empty', '-qm', 'unrelated root')
        review_base = git('rev-parse', 'HEAD')
        git('checkout', '-q', '--detach', base)
    legs = {leg.id: leg for leg in (*DEFAULT_LEGS, *EXPLICIT_LEGS)}
    primary, alternate = legs['opencode-go-deepseek-v4-flash'], legs[REVIEW_SONNET]
    auth_failure = outcome in ('auth_dirty', 'agy_auth_dirty', 'auth_clean')
    if outcome == 'agy_auth_dirty':
        primary = legs['agy-gemini-4-hydrogen-high']
    fallthrough = outcome in ('dirty_fallthrough', 'clean_fallthrough', 'auth_clean')
    planned = (primary, alternate) if fallthrough else (alternate if outcome == 'sonnet_completed' else primary,)
    for name in ('PG_URL', 'PG_TOKEN_FILE', 'PLANGRAPH_PLACED_HOST', 'PLANGRAPH_SPAWN_NOTIFY_CMD'):
        monkeypatch.delenv(name, raising=False)
    monkeypatch.setenv('PLANGRAPH_HOST_NAME', 'worker')
    if auth_failure or outcome == 'auth_mention_dirty':
        monkeypatch.setenv('XDG_STATE_HOME', str(tmp_path / 'host-state'))
    monkeypatch.setenv('PLANGRAPH_ADMISSION_WAIT_S', '0')
    monkeypatch.setattr(overflow, 'registry_caps', lambda: {'hosts': []})
    monkeypatch.setattr(overflow, 'placement_config', lambda *_: {
        'hosts': {'worker': {'orchestration_only': True}} if outcome == 'orchestration_only' else {},
        'public_repos': [],
    })
    monkeypatch.setattr(seat_spawn, 'resources', lambda _: (0, 0 if outcome == 'memory_low' else 50000))
    monkeypatch.setattr(host_ready, 'local_disk_admission', lambda *_args, **_opts: (
        None, 'disk_low: fixture' if outcome == 'disk_low' else None))
    service = spawn_service(state=tmp_path / 'state')
    service.runner.default_cwd = str(receiver)
    async def admit(*args, **kwargs):
        return True
    monkeypatch.setattr('plangraph.spawner.service.admit_base', admit)
    launch_env = {'FIXTURE_HARNESS_ENV': 'keep'}
    if outcome == 'shell_missing':
        launch_env['PATH'] = str(tmp_path / 'no-shell')
    monkeypatch.setattr('plangraph.spawner.service.writer_launch', lambda prompt, *_: (prompt, launch_env))
    monkeypatch.setattr(service, '_annotate_spawn', lambda *args: None)
    async def prompt(*args, **kwargs):
        return 'fixture'
    monkeypatch.setattr(service, '_prepare_leg_prompt', prompt)
    monkeypatch.setattr(service, '_continue_writer', admit)
    ready = asyncio.Event()
    paths, launches, prompts = [], [], []
    archive_request = None
    if outcome.startswith('archive_'):
        selector = 'test(=checks_candidate_head)'
        archive, receipt = tmp_path / 'candidate.tar.zst', tmp_path / 'receipt.json'
        archive.write_bytes(b'hermetic archive stand-in')
        archive.chmod(0o600)
        archive_hash = hashlib.sha256(archive.read_bytes()).hexdigest()
        data = dict(version=1, head=head, base=review_base, tree=tree, archive_sha256=archive_hash,
                    archive_size=archive.stat().st_size, selectors=[selector], toolchain='cargo fixture',
                    nextest='nextest fixture', binaries_metadata_sha256='a' * 64,
                    cargo_metadata_sha256='b' * 64, archive_builds=1,
                    replay=[dict(selector=selector, passed=1, failed=0)])
        if outcome == 'archive_zero':
            data['replay'][0]['passed'] = 0
        if outcome == 'archive_wrong_tree':
            data['tree'] = 'c' * 40
        if outcome == 'archive_wrong_digest':
            archive.write_bytes(b'tampered after producer seal')
        receipt.write_text(json.dumps(data))
        receipt.chmod(0o600)
        if outcome == 'archive_link':
            if not hasattr(Path, 'symlink_to') or __import__('os').name == 'nt':
                pytest.skip('fixture requires symlink creation')
            moved = archive.with_suffix('.immutable')
            archive.rename(moved)
            archive.symlink_to(moved)
        archive_request = dict(archive=str(archive), receipt=str(receipt),
                               receipt_sha256=hashlib.sha256(receipt.read_bytes()).hexdigest(),
                               selectors=['test(=other)' if outcome == 'archive_wrong_selector' else selector])

    async def launch(chosen, cwd, **options):
        launches.append(chosen.id)
        prompts.append((chosen.tool_mode, options['prompt']))
        checkout = Path(cwd)
        assert checkout != receiver
        assert (checkout / 'source').read_text() == 'head'
        assert git('rev-parse', 'HEAD', cwd=checkout) == head
        assert git('branch', '--show-current', cwd=checkout) == ''
        # Let the regressed second launch observe the first leg's untracked file.
        dirt = '?? review-output' if outcome == 'dirty_fallthrough' and chosen.id == alternate.id else ''
        assert git('status', '--porcelain=v1', '--untracked-files=all', cwd=checkout) == dirt
        assert options['extra_env']['FIXTURE_HARNESS_ENV'] == 'keep'
        if outcome == 'archive_verified':
            assert options['extra_env']['PLANGRAPH_REVIEW_TEST_ARCHIVE'] == archive_request['archive']
        target = Path(options['extra_env']['CARGO_TARGET_DIR'])
        assert target == checkout.parent / 'build' / 'target'
        if chosen.id == REVIEW_SONNET:
            assert '+head' in options['prompt']
            assert 'use repository tools to verify' in options['prompt']
        assert checkout.parent.is_relative_to(service.state)
        target.mkdir(exist_ok=True)
        (target / 'build-output').touch()
        paths.extend(path for path in (checkout, target) if path not in paths)
        ready.set()
        if outcome == 'launch_failed':
            raise OSError('fixture launch failed')
        if outcome == 'cancelled':
            await asyncio.Future()
        if outcome == 'moved_head':
            git('checkout', '--detach', base, cwd=checkout)
        elif outcome == 'attached_branch':
            git('checkout', '-qb', 'review-fixture', cwd=checkout)
        elif outcome in ('unstaged_file', 'staged_file'):
            (checkout / 'source').write_text('edited by review')
            if outcome == 'staged_file':
                git('add', 'source', cwd=checkout)
        elif outcome == 'untracked_file' or (outcome == 'dirty_fallthrough' and chosen.id == primary.id):
            (checkout / 'review-output').touch()
        elif outcome == 'unreadable_checkout':
            (checkout / '.git').rename(checkout / 'git-disabled')
        if (auth_failure or outcome == 'auth_mention_dirty') and chosen.id == primary.id:
            from plangraph.spawner.opencode_answer import AGY_MISSING_RESULT
            if outcome != 'auth_clean':
                (checkout / 'review-output').touch()
            diagnostic = ('Test output mentions authentication required for the fixture.'
                          if outcome == 'auth_mention_dirty'
                          else 'Error: authentication required. Run login to log in.')
            return JobInfo('fixture-auth', 'failed', 'review', chosen.model, role='review', exit_code=1,
                           cwd=cwd, stderr=diagnostic + '\n'
                           + (AGY_MISSING_RESULT if chosen.harness == 'agy' else ''))
        if fallthrough and chosen.id == primary.id:
            return JobInfo('fixture-first', 'failed', 'review', chosen.model, role='review', exit_code=1,
                           cwd=cwd, stderr='not_served_on_host: fixture')
        job = JobInfo('fixture', 'completed', 'review', chosen.model, role='review', exit_code=0, cwd=cwd,
                      served_model=chosen.model, served_family=chosen.family,
                      stdout='Reviewed source.\nFILES READ: ./source\nTEST-GAMING: no - searched source: 0 hits\nVERDICT: ACCEPT\n')
        job.response_finish_reason, job.prompt_sha256 = 'stop', 'a' * 64
        service.runner.jobs[job.job_id] = job
        return job

    monkeypatch.setattr(service.runner, 'spawn', launch)
    async def run():
        card = {'review_workspace': True, 'repository_review_required': True, 'item_key': 'demo:ITEM',
                'diff_ref': {'repo': str(receiver), 'base': review_base, 'head': head}}
        if outcome != 'ordinary_review':
            card['native_writer_run'] = 'run-writer'
        if archive_request is not None:
            card['review_archive'] = archive_request
        record = await service.spawn(
            card=card,
            prompt='fixture', role='review', writer_families=('openai',),
            _plan=SpawnPlan(planned, (), 'fixture', (), ()))
        refusal = {
            'ordinary_review': 'review workspace requires a registered worker host',
            'orchestration_only': 'review workspace requires a registered worker host',
            'disk_low': 'disk_low: fixture',
            'memory_low': 'memory:',
        }.get(outcome)
        if refusal:
            assert record['status'] == 'refused'
            assert refusal in record['reason']
            assert not paths
            return
        assert record['status'] == 'running', record.get('reason')
        task = service.tasks[record['run_id']]
        if outcome == 'cancelled':
            await asyncio.wait_for(ready.wait(), 5)
            await service.cancel(record['run_id'])
        await asyncio.gather(task, return_exceptions=True)
        final = service.result(record['run_id'])
        assert final['head_sha'] == head
        if outcome in _PREFLIGHT_REFUSALS:
            assert final['status'] == 'refused' and _PREFLIGHT_REFUSALS[outcome] in final['error'], final
            assert not launches and not paths
            assert not Path(final['review_checkout']).exists()
            return
        if outcome == 'archive_verified':
            assert final['review_archive']['receipt_sha256'] == archive_request['receipt_sha256']
            assert final['review_archive']['head'] == head
            assert final['review_archive']['passed'] == 1
        if outcome in ('completed', 'sonnet_completed', 'clean_fallthrough'):
            assert final['cwd'] == str(paths[0])
        assert final['host'] == 'worker'
        assert final['item_key'] == 'demo:ITEM'
        journal = service.state / 'runs' / record['run_id'] / 'verdict.json'
        delivery = json.loads(journal.read_text())
        assert delivery['status'] == 'skipped'
        assert delivery['reason'] == 'native writer review precedes Keeper seat admission'
        assert (delivery['item_key'], delivery['host'], delivery['head_sha']) == ('demo:ITEM', 'worker', head)
        assert len(paths) == 2 and all(not path.exists() for path in paths)
        assert completion_event(final, paths[0])['head_sha'] == head
        assert git('rev-parse', 'HEAD') == base
        assert git('status', '--porcelain=v1', '--untracked-files=all') == ''
        artifacts = [journal.with_name(name) for name in ('evidence.json', 'review.txt')]
        if outcome == 'auth_clean':
            assert final['attempts'][0]['skip_reason'] == 'auth_required'
            assert final['status'] == 'completed' and final['chosen_leg']['id'] == alternate.id
            assert all(path.is_file() for path in artifacts)
        elif auth_failure:
            assert (final['status'], final['reason'], final['host']) == ('failed', 'auth_required', 'worker')
            assert 'working tree is not clean' in final['error']
            from plangraph.spawner import leg_state
            model = leg_state.leg_key(primary)
            assert leg_state.leg_status(model)['reason'] == 'auth_required'
            assert not leg_state.record_auth_required(model)
            leg_state.record_probe_pass(model, 'review-probe')
            assert leg_state.leg_status(model)['state'] == 'ok'
            assert not any(path.exists() for path in artifacts)
        elif outcome in _DIRTY_REVIEW_OUTCOMES or outcome == 'auth_mention_dirty':
            assert final['status'] == 'failed', final.get('error')
            assert (final['reason'], final['exit_code']) == ('review_checkout_dirty', 1)
            assert not any(path.exists() for path in artifacts)
        else:
            assert final['status'] == {'launch_failed': 'failed', 'sonnet_completed': 'completed',
                                       'clean_fallthrough': 'completed', 'archive_verified': 'completed'}.get(
                outcome, outcome), final.get('error')
            if final['status'] == 'completed':
                assert (final['chosen_leg']['id'], final['finish_reason']) == (planned[-1].id, 'stop')
                assert all(path.is_file() for path in artifacts)
        assert launches == [leg.id for leg in (
            planned if outcome in ('clean_fallthrough', 'auth_clean') else planned[:1])]
        for tool_mode, text in prompts:
            if outcome == 'archive_verified':
                assert 'without rebuilding the candidate' in text
            elif tool_mode == 'tools':
                assert 'Build only as part of a targeted review test allowed by your tools.' in text

    asyncio.run(run())


@pytest.mark.parametrize("case", ["admitted", "missing-cwd", "refused", "down", "dry-run", "native-writer"])
def test_seat_admission_at_launch_boundary(launch_leg_case, monkeypatch, case):
    from urllib.error import HTTPError, URLError

    from plangraph.routing_errors import SpawnRefused
    from plangraph.spawner.notify import KeeperSink

    seat, record, chosen, jobs, calls = launch_leg_case
    jobs[0].events = []
    record["item_key"] = "demo:A"
    if case == "native-writer":
        record["native_writer_run"] = "run-writer"
    if case != "missing-cwd":
        record["cwd"] = seat.runner.default_cwd
    binding = {"key": "demo:A", "epoch": 1, "round": 2, "head": "a" * 40, "seat_run": record["run_id"]}
    admissions = []
    monkeypatch.setenv("PG_URL", "http://keeper.invalid")
    monkeypatch.setenv("PG_TOKEN_FILE", "fixture-token")

    def admit(self, pending, cwd):
        admissions.append(cwd)
        assert not seat._path(pending["run_id"]).exists() and not calls
        if case == "refused":
            raise HTTPError(self.url, 409, "stale", {}, None)
        if case == "down":
            raise URLError("unreachable")
        pending["request"] = {"verdict_binding": binding}

    spawn = seat.runner.spawn

    async def inspect_launch(**options):
        path = seat._path(record["run_id"])
        if case in ("dry-run", "native-writer"):
            assert not path.exists()
        else:
            assert json.loads(path.read_text())["request"]["verdict_binding"] == binding
        return await spawn(**options)

    monkeypatch.setattr(KeeperSink, "admit_seat_verdict", admit)
    seat.runner.spawn = inspect_launch
    launch = seat._launch_leg(record, chosen, prompt_record=None, dry_run=case == "dry-run")
    if case in ("refused", "down"):
        with pytest.raises(SpawnRefused, match="seat admission failed"):
            asyncio.run(launch)
        assert not calls and not seat._path(record["run_id"]).exists()
    else:
        assert asyncio.run(launch) is jobs[0]
        assert len(calls) == 1
    assert admissions == ([] if case in ("dry-run", "native-writer") else [seat.runner.default_cwd])


def test_seat_admission_reports_masked_keeper_conflict(launch_leg_case, monkeypatch, tmp_path):
    """A refused HTTP response reaches the run reason without exposing its bearer."""
    from io import BytesIO
    from types import SimpleNamespace
    from urllib.error import HTTPError

    from plangraph.routing_errors import SpawnRefused
    from plangraph.spawner import notify

    seat, record, chosen, _, calls = launch_leg_case
    record['item_key'] = 'demo:A'
    token_file = tmp_path / 'token'
    token_file.write_text('fixture-credential')
    monkeypatch.setenv('PG_URL', 'https://keeper.invalid')
    monkeypatch.setenv('PG_TOKEN_FILE', str(token_file))
    monkeypatch.setattr(notify.KeeperSink, 'item', lambda *_: {'epoch': 1, 'round': 2})
    monkeypatch.setattr(notify.subprocess, 'check_output', lambda *a, **kw: 'a' * 40)

    def refuse(request, timeout):
        body = BytesIO(b'{"error":"conflict","msg":"seat admission head is no longer current\\nfixture-credential"}')
        raise HTTPError(request.full_url, 409, 'Conflict', {}, body)

    monkeypatch.setattr(notify.urllib.request, 'build_opener', lambda *_: SimpleNamespace(open=refuse))
    with pytest.raises(SpawnRefused, match='HTTP 409.*conflict.*head is no longer current') as exc:
        asyncio.run(seat._launch_leg(record, chosen, prompt_record=None))
    assert 'fixture-credential' not in str(exc.value)
    assert '--item' in str(exc.value)
    assert not calls
