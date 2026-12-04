"""Real-Git regressions for fresh worktree admission from a stale caller."""
import asyncio

import pytest

from test_spawner_base_fresh import advance, dispatch, git, repository

pytestmark = pytest.mark.real_base_fresh


@pytest.mark.parametrize('hardened', [False, True])
@pytest.mark.parametrize('detached', [False, True])
@pytest.mark.parametrize('pinned', [False, True])
def test_fresh_worktree_does_not_admit_the_stale_caller(repository, dispatch, hardened, detached, pinned):
    origin, repo = repository
    old = advance(origin, repo)
    if detached:
        git(repo, 'checkout', '--detach', old)
    service, calls = dispatch[0](hardened), dispatch[1]
    options = dict(leg='cx-gpt-6.2-sol-medium', override_reason='hermetic admission test') if pinned else {}
    record = asyncio.run(service.spawn({'estimate_tokens': 100}, 'Implement a tested change',
        run_worktree=True, wait_seconds=None, **options))
    expected = git(origin, 'rev-parse', 'main')
    assert record['status'] == 'completed', record
    assert len(calls) == 1
    assert record['run_worktree']['base_sha'] == expected
    assert git(record['cwd'], 'rev-parse', 'HEAD') == expected
    assert git(repo, 'rev-parse', 'HEAD') == (old if detached else expected)


@pytest.mark.parametrize('tracked', [False, True])
def test_current_main_needs_no_fast_forward_even_when_dirty(repository, tmp_path, tracked):
    from plangraph.spawner.base_fresh import fresh_worktree_base
    origin, repo = repository
    path = repo / 'local.txt'
    if tracked:
        path.write_text('committed')
        git(repo, 'add', path.name)
        git(repo, 'commit', '-m', 'tracked file')
        git(repo, 'push', 'origin', 'HEAD:main')
    path.write_text('preserve this local work')
    before = git(repo, 'status', '--porcelain')
    expected = git(origin, 'rev-parse', 'main')
    sha = fresh_worktree_base(repo)
    git(repo, 'worktree', 'add', '--detach', str(tmp_path / 'fresh-tree'), sha)
    assert sha == expected == git(repo, 'rev-parse', 'HEAD')
    assert path.read_text() == 'preserve this local work'
    assert git(repo, 'status', '--porcelain') == before


def test_cancel_during_creation_waits_and_cleans_owned_attempt(repository, dispatch, monkeypatch):
    import threading
    from plangraph.spawner import git_guard
    origin, repo = repository
    service = dispatch[0](False)
    entered, release = threading.Event(), threading.Event()
    create = git_guard.create
    made = []
    def blocked(*args, **kwargs):
        entered.set()
        assert release.wait(5)
        metadata = create(*args, **kwargs)
        made.append(metadata)
        return metadata
    monkeypatch.setattr(git_guard, 'create', blocked)
    async def exercise():
        record = {'run_id': 'run-cancelcreate', 'cwd': str(repo)}
        card = {'lane_branch': 'lane/cancel-create'}
        task = asyncio.create_task(git_guard.prepare_worktree(service, record, card, True))
        assert await asyncio.to_thread(entered.wait, 5)
        task.cancel()
        release.set()
        with pytest.raises(asyncio.CancelledError):
            await task
        # The creation thread must have finished before cancellation returns.
        assert made
        assert not (git_guard.Path(made[0]['path'])).exists()
        assert 'lane/cancel-create' not in git(repo, 'branch', '--list')
        # A named lane is immediately reusable, not an orphan branch.
        metadata = await git_guard.prepare_worktree(service, {'run_id': 'run-retry', 'cwd': str(repo)}, card, True)
        assert git(metadata['cwd'], 'rev-parse', 'HEAD') == git(origin, 'rev-parse', 'main')
    asyncio.run(exercise())


@pytest.mark.parametrize('hardened', [False, True])
def test_refused_owned_lane_is_reusable_after_origin_advances(repository, dispatch, monkeypatch, hardened):
    from pathlib import Path
    from plangraph.spawner import service as service_module, runner as runner_module
    origin, repo = repository
    service, calls = dispatch[0](hardened), dispatch[1]
    admit = service_module.admit_base
    raced = False
    async def advance_before_launch(*args, launch=False, **kwargs):
        nonlocal raced
        if launch and not raced:
            raced = True
            advance(origin, repo)
        return await admit(*args, launch=launch, **kwargs)
    monkeypatch.setattr(service_module, 'admit_base', advance_before_launch)
    monkeypatch.setattr(runner_module, 'admit_base', advance_before_launch)
    card = {'estimate_tokens': 100, 'lane_branch': 'lane/retry-race'}
    first = asyncio.run(service.spawn(card, 'Implement a tested change', run_worktree=True, wait_seconds=None))
    assert first['status'] == 'failed' and first['reason'] == 'base_stale: behind=2'
    assert not Path(first['run_worktree']['path']).exists()
    assert not git(repo, 'branch', '--list', card['lane_branch'])
    assert not calls
    retry = asyncio.run(service.spawn(card, 'Implement a tested change', run_worktree=True, wait_seconds=None))
    assert retry['status'] == 'completed', retry
    assert retry['run_worktree']['base_sha'] == git(origin, 'rev-parse', 'main')
    assert len(calls) == 1


def _bundle_case(repo, tmp_path, monkeypatch, *, source=None, origin=None, digest=None):
    """A placed worker whose review proof names a bundle; returns the admit_base arguments."""
    import hashlib
    import json
    from types import SimpleNamespace
    holder = source or repo
    base = git(holder, 'rev-parse', 'HEAD')
    git(holder, 'commit', '--allow-empty', '-m', 'reviewed head')
    head = git(holder, 'rev-parse', 'HEAD')
    git(holder, 'update-ref', 'refs/review/base', base)
    git(holder, 'update-ref', 'refs/review/head', head)
    directory = tmp_path / 'staged'
    directory.mkdir()
    git(holder, 'bundle', 'create', str(directory / 'review.bundle'), 'refs/review/base', 'refs/review/head')
    (directory / 'prompt.txt').write_text('prompt')
    sha = lambda name: hashlib.sha256((directory / name).read_bytes()).hexdigest()
    proof = dict(directory=str(directory), repo=str(repo), base=base, head=head,
                 sha256=digest or sha('review.bundle'), prompt_sha256=sha('prompt.txt'))
    if origin:
        proof['origin'] = origin
    monkeypatch.setenv('PLANGRAPH_PLACED_HOST', 'worker')
    monkeypatch.setenv('PLANGRAPH_REVIEW_BUNDLE_INPUT', json.dumps(proof))
    service = SimpleNamespace(_save=lambda record: None, runner=SimpleNamespace(default_cwd=str(repo)))
    record = {'role': 'review', 'cwd': str(repo), 'run_id': 'run-fixture'}
    card = {'diff_ref': {'repo': str(repo), 'base': base, 'head': head}}
    return service, record, card, head


def test_verified_bundle_is_admitted_against_the_controller_origin(repository, tmp_path, monkeypatch):
    from plangraph.spawner.base_fresh import admit_base
    origin, repo = repository
    tip = git(origin, 'rev-parse', 'main')
    git(repo, 'checkout', '--detach')
    service, record, card, _ = _bundle_case(repo, tmp_path, monkeypatch, origin=tip)
    assert asyncio.run(admit_base(service, record, card))


def test_verified_bundle_refuses_a_cached_origin_older_than_the_controller_tip(repository, tmp_path, monkeypatch):
    from plangraph.spawner.base_fresh import admit_base
    origin, repo = repository
    git(repo, 'checkout', '--detach')
    service, record, card, _ = _bundle_case(repo, tmp_path, monkeypatch, origin='a' * 40)
    assert not asyncio.run(admit_base(service, record, card))
    assert 'cached origin differs' in record['reason']


@pytest.mark.parametrize('controller_advanced', [False, True])
def test_bundle_waiver_cannot_override_a_stale_cached_origin(repository, tmp_path, monkeypatch, controller_advanced):
    from plangraph.keeper import evidence_decisions
    from plangraph.spawner.base_fresh import admit_base

    origin, repo = repository
    old = advance(origin, repo)
    git(repo, 'fetch', 'origin', 'main')
    cached = git(repo, 'rev-parse', 'origin/main')
    git(repo, 'checkout', '--detach', cached)
    if controller_advanced:
        upstream = tmp_path / 'upstream'
        git(upstream, 'commit', '--allow-empty', '-m', 'controller advances again')
        git(upstream, 'push', 'origin', 'HEAD:main')
    tip = git(origin, 'rev-parse', 'main')
    service, record, card, _ = _bundle_case(repo, tmp_path, monkeypatch, origin=tip)
    git(repo, 'checkout', '--detach', old)

    decisions = tmp_path / 'decisions.md'
    decisions.write_text(f'| D-123 | date | Source: operator Waives: spawn-base:{old} Origin: {cached} |\n')
    monkeypatch.setenv('PLANGRAPH_BASE_DECISIONS_FILE', str(decisions))
    monkeypatch.setattr(evidence_decisions, 'read_decisions_origin', lambda path: path.read_text())
    card['base_decision'] = 'D-123'

    assert asyncio.run(admit_base(service, record, card)) == (not controller_advanced), record
    if controller_advanced:
        assert record['behind'] == 2
        assert 'cached origin differs' in record['reason']


@pytest.mark.parametrize('fault', [None, 'floor', 'destination', 'receipt', 'delta'])
def test_native_review_uses_the_witnessed_floor_and_exact_destination(repository, fault):
    from copy import deepcopy
    from types import SimpleNamespace
    from plangraph.spawner.base_fresh import admit_base

    _, repo = repository
    floor = git(repo, 'rev-parse', 'HEAD')
    git(repo, 'commit', '--allow-empty', '-m', 'Side destination')
    destination = git(repo, 'rev-parse', 'HEAD')
    git(repo, 'commit', '--allow-empty', '-m', 'Reviewed update')
    head = git(repo, 'rev-parse', 'HEAD')
    run_id = 'run-fixture'
    pin = f'refs/plangraph/native/{run_id}/base'
    git(repo, 'update-ref', pin, destination)
    binding = dict(head=head, base=destination, main=floor, observed_main=floor,
                   upstream_floor=floor, diff_base=destination, mode='current')
    writer = dict(run_id=run_id, role='implement', status='running', run_kind='native-codex',
                  base_admitted=True, repo=str(repo), base_sha=destination, final_head=head,
                  review_base=binding, fast_checks=dict(head=head, status='passed',
                                                        review_base=deepcopy(binding)))
    card = dict(review_workspace=True, native_writer_run=run_id,
                diff_ref=dict(repo=str(repo), head=head, base=destination))
    if fault == 'floor':
        binding['upstream_floor'] = destination
        writer['fast_checks']['review_base']['upstream_floor'] = destination
    elif fault == 'destination':
        git(repo, 'update-ref', pin, floor)
    elif fault == 'receipt':
        writer['fast_checks']['review_base']['base'] = floor
    elif fault == 'delta':
        card['diff_ref']['base'] = floor
    service = SimpleNamespace(result=lambda _: writer, _save=lambda _: None)
    for at_launch in (False, True):
        record = dict(role='review', cwd=str(repo))
        assert asyncio.run(admit_base(service, record, card, launch=at_launch)) == (fault is None), record
        if fault:
            assert record['reason'].startswith('base_stale: native review'), record
        else:
            assert record['review_base'] == binding


@pytest.mark.parametrize('forgery', ['digest', 'missing_head'])
def test_forged_bundle_variable_is_refused(repository, tmp_path, monkeypatch, forgery):
    from plangraph.spawner.base_fresh import admit_base
    origin, repo = repository
    git(repo, 'checkout', '--detach')
    if forgery == 'digest':
        service, record, card, _ = _bundle_case(repo, tmp_path, monkeypatch, digest='0' * 64)
    else:
        # A well-formed bundle whose commits the worker never received: the variable alone proves nothing.
        elsewhere = tmp_path / 'elsewhere'
        git(tmp_path, 'clone', str(origin), str(elsewhere))
        service, record, card, _ = _bundle_case(repo, tmp_path, monkeypatch, source=elsewhere)
    assert not asyncio.run(admit_base(service, record, card))
    assert record['reason'] == 'review_bundle_unverified'
