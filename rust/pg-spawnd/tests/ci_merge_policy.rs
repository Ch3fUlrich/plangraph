//! Exercise the actual Python entry points from Rust regression tests.
#[cfg(test)]
#[path = "../../test_support/python.rs"]
mod test_python;

#[path = "ci_merge_policy/python_inputs.rs"]
mod python_inputs;

use std::path::PathBuf;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}
fn python(source: &str) {
    let fixture = tempfile::tempdir().unwrap();
    let mut command = test_python::command();
    pg_worker_core::git_test_support::configure(&mut command, fixture.path());
    let output = command
        .args(["-c", source])
        .current_dir(root())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn prepush_refuses_invalid_trailers_before_scrub_or_preflight() {
    python(
        r#"
import io, os, pathlib, runpy, subprocess, tempfile
from unittest.mock import patch
hook = runpy.run_path('tools/hooks/pre-push')
f = hook['push_main']
g = f.__globals__
with tempfile.TemporaryDirectory() as tmp:
    def git(*args):
        return subprocess.check_output(['git', '-C', tmp, *args], stderr=subprocess.PIPE).decode().strip()
    git('init', '-q')
    git('config', 'user.name', 'Test')
    git('config', 'user.email', 'test@example.invalid')
    git('commit', '--allow-empty', '-qm', 'baseline')
    base = git('rev-parse', 'HEAD')
    git('update-ref', 'refs/remotes/origin/main', base)
    path = pathlib.Path(tmp, '.github/workflows/tests.yml')
    path.parent.mkdir(parents=True)
    for trailer, expected in [('Hand-Edit: fixture', 'hand-edit touches auth/door'), ('Writer: codex/gpt-6.2-sol-medium', 'gate edit without Gate-Edit')]:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(trailer)
        git('add', '.')
        git('commit', '-qm', 'fixture\n\nPlan-Item: plangraph:TEST\n' + trailer)
        head = git('rev-parse', 'HEAD')
        old = os.getcwd()
        os.chdir(tmp)
        try:
            err = io.StringIO()
            with patch.dict(g, file_size_gate=lambda: 0), patch.object(g['sc'], 'build_config', side_effect=AssertionError('scrub started before trailer refusal')), patch('sys.stdin', io.StringIO(f'refs/heads/topic {head} refs/heads/topic {base}\n')), patch('sys.stderr', err):
                assert f() != 0
            assert expected in err.getvalue(), err.getvalue()
        finally:
            os.chdir(old)
        git('reset', '--hard', base)
"#,
    );
}

#[test]
fn browser_selection_and_failure_are_enforced() {
    python(
        r#"
import sys
sys.path.insert(0, 'tools')
import ci_select as ci
assert ci.select(['src/plangraph/keeper/store.py'])['browser'] is False
workflow_selection = ci.select(['.github/workflows/tests.yml'])
assert {job for job, selected in workflow_selection.items() if selected} == {'pytest', 'rust'}
for path in ['src/plangraph/web/app.js', 'tests/browser/test_ui.py', 'requirements-ci.txt', 'vendor/htmx.js', 'tests/conftest.py', 'pyproject.toml', 'src/plangraph/render.py']:
    assert ci.select([path])['browser'] is True, path
needs = {'select': {'result': 'success', 'outputs': {s: 'true' for s in ci.SUITES}}}
needs.update({s: {'result': 'success'} for s in ci.ALWAYS + ci.SUITES})
needs['browser']['result'] = 'failure'
assert 'browser: failure' in ci.gate(needs)
"#,
    );
}

#[test]
fn full_tier_requires_windows_and_every_workflow_job() {
    python(
        r#"
import sys
sys.path.insert(0, 'tools')
import ci_select as ci
needs = {'select': {'result': 'success', 'outputs': {'full': 'true', **{s: 'false' for s in ci.SUITES}}}}
needs.update({s: {'result': 'success'} for s in ci.ALWAYS + ci.SUITES})
needs['rust-test'] = {'result': 'success'}
needs['rust-windows'] = {'result': 'skipped'}
assert ci.gate(needs) == ['rust-windows: skipped'], ci.gate(needs)
"#,
    );
    // A Windows checkout may carry CRLF line ends; the job scan below splits on LF.
    let workflow = std::fs::read_to_string(root().join(".github/workflows/tests.yml"))
        .unwrap()
        .replace("\r\n", "\n");
    let jobs = workflow.split_once("\njobs:\n").unwrap().1;
    let names: std::collections::BTreeSet<_> = jobs
        .lines()
        .filter_map(|line| {
            let name = line.strip_prefix("  ")?.strip_suffix(':')?;
            (!name.starts_with(' ') && !name.contains(' ')).then_some(name)
        })
        .collect();
    let gate = jobs.split_once("\n  ci-gate:\n").unwrap().1;
    let needed: std::collections::BTreeSet<_> = gate
        .lines()
        .find_map(|line| line.trim().strip_prefix("needs: ["))
        .unwrap()
        .trim_end_matches(']')
        .split(", ")
        .collect();
    assert_eq!(
        needed,
        names
            .into_iter()
            // readme-clean is an optional job, outside the required set (e9ba72555).
            .filter(|name| *name != "ci-gate" && *name != "readme-clean")
            .collect()
    );
    let browser = jobs
        .split_once("\n  browser:\n")
        .unwrap()
        .1
        .split("\n  pytest-postgres:")
        .next()
        .unwrap();
    assert!(browser.contains("needs: select"));
    assert!(browser.contains("if: needs.select.outputs.browser == 'true'"));
    let selection = jobs.split_once("\n  scrub:").unwrap().0;
    for input in [
        "PR_BASE_REF",
        "PR_HEAD_REF",
        "PR_LABELS",
        "--event",
        "--base-ref",
        "--head-ref",
        "--labels",
        "steps.sel.outputs.browser",
        "steps.sel.outputs.full",
    ] {
        assert!(selection.contains(input), "missing {input}");
    }
    assert!(!selection.contains("PR_DRAFT"));
    assert_eq!(selection.matches("--full").count(), 1);
    assert!(
        selection.contains(concat!(
            "          extra=()\n",
            "          if [ \"$REUSE_FULL\" = true ]; then\n",
            "            extra=(--full)\n",
        )),
        "only the full-run reuse fallback may force full selection"
    );
    for input in ["--event", "--base-ref", "--head-ref", "--labels"] {
        assert!(gate.contains(input), "ci-gate missing {input}");
    }
    let suite_jobs = jobs.split_once("\n  ci-gate:\n").unwrap().0;
    assert_eq!(suite_jobs.matches("needs.select.outputs.full").count(), 4);
    assert!(gate.contains("- name: Post ci-full evidence"));
    assert!(gate.contains(
        "success() && github.event_name == 'pull_request' && needs.select.outputs.full == 'true'"
    ));
    assert!(workflow.contains("types: [opened, synchronize, reopened, edited, labeled]"));
    assert!(!workflow.contains("ready_for_review"));
}

#[test]
fn land_requires_exact_full_run_and_records_reruns() {
    python(
        r#"
import sys
from unittest.mock import patch
sys.path.insert(0, 'tools')
import merge_batch_land as land
head = 'a' * 40
run = {'id': 7, 'head_sha': head, 'head_branch': 'batch/test', 'event': 'pull_request', 'status': 'completed', 'conclusion': 'success', 'run_attempt': 1}
names = ['select', 'scrub', 'file-size', 'new-code-lang', 'changelog-docs', 'readme-clean', 'pytest (0)', 'pytest (1)', 'pytest (2)', 'pytest-postgres (0)', 'pytest-postgres (1)', 'pytest-postgres (2)', 'browser', 'rust', 'rust-test (0)', 'rust-test (1)', 'rust-test (2)', 'rust-windows', 'rust-worker', 'rust-spike', 'ci-gate']
steps = [{'name': s, 'status': 'completed', 'conclusion': 'success'} for s in land.PUSH_PYTEST_STEP.values()]
jobs = [{'name': n, 'status': 'completed', 'conclusion': 'success', 'steps': steps} for n in names]
def api(*args):
    path = args[1]
    if '/jobs?' in path:
        return {'total_count': len(jobs), 'jobs': jobs}
    if '/attempts/' in path:
        return run
    if '/runs/' in path:
        return run
    return {'workflow_runs': [run]}
with patch.object(land, 'gh_json', side_effect=api):
    assert land.require_full_run('o/r', head, 'batch/test') == []
    for bad in ('skipped', 'failure', 'cancelled'):
        jobs[names.index('rust-windows')]['conclusion'] = bad
        try:
            land.require_full_run('o/r', head, 'batch/test')
            raise AssertionError('accepted ' + bad)
        except land.MergeBatchError as exc:
            assert 'rust-windows' in str(exc), str(exc)
    jobs[names.index('rust-windows')]['conclusion'] = 'success'
    jobs.pop(names.index('rust-windows'))
    try:
        land.require_full_run('o/r', head, 'batch/test')
        raise AssertionError('accepted missing windows')
    except land.MergeBatchError as exc:
        assert 'rust-windows' in str(exc)
    jobs.append({'name': 'rust-windows', 'status': 'completed', 'conclusion': 'success'})
    run['head_sha'] = 'b' * 40
    try:
        land.require_full_run('o/r', head, 'batch/test')
        raise AssertionError('accepted wrong head')
    except land.MergeBatchError:
        pass
    run['head_sha'] = head
    run['run_attempt'] = 2
    reruns = land.require_full_run('o/r', head, 'batch/test')
    assert reruns and 'rust-windows' in '\n'.join(reruns)
    # A PR run that reused a verified full dispatch skips the heavy suites. The dispatch on the
    # same head holds the full job set, so land accepts it instead of relabelling ci-full forever.
    reused = dict(run, id=9, run_attempt=1)
    dispatch = dict(run, id=10, event='workflow_dispatch', run_attempt=1)
    fast = {'select', 'scrub', 'file-size', 'new-code-lang', 'changelog-docs', 'ci-gate'}
    reused_jobs = [dict(job, conclusion='skipped') if job['name'] not in fast else dict(job) for job in jobs]
    dispatch_jobs = [dict(job) for job in jobs]
    dispatches = [dispatch]
    def reuse_api(*args):
        path = args[1]
        if '/jobs?' in path:
            found = reused_jobs if '/runs/9/' in path else dispatch_jobs
            return {'total_count': len(found), 'jobs': found}
        if '/attempts/' in path:
            return dispatch if '/runs/10/' in path else reused
        if 'event=workflow_dispatch' in path:
            return {'workflow_runs': dispatches}
        return {'workflow_runs': [reused]}
    with patch.object(land, 'gh_json', side_effect=reuse_api):
        assert land.require_full_run('o/r', head, 'batch/test') == []
        # Refuse with the last candidate's problems, not the skipped reuse run's list: the dispatch
        # failure must be the one reported.
        next(job for job in reused_jobs if job['name'] == 'rust-windows')['conclusion'] = 'failure'
        next(job for job in dispatch_jobs if job['name'] == 'rust-windows')['conclusion'] = 'skipped'
        try:
            land.require_full_run('o/r', head, 'batch/test')
            raise AssertionError('accepted a dispatch without the full job set')
        except land.MergeBatchError as exc:
            assert 'rust-windows=skipped' in str(exc), str(exc)
        # An accepted dispatch records its own rerun attempts and the dispatch runs it replaced.
        next(job for job in dispatch_jobs if job['name'] == 'rust-windows')['conclusion'] = 'success'
        dispatch['run_attempt'] = 2
        dispatches.append(dict(dispatch, id=8, run_attempt=1))
        reruns = land.require_full_run('o/r', head, 'batch/test')
        text = '\n'.join(reruns)
        assert 'tests run 10 attempt 2 at ' + head in text, text
        assert 'tests run 10 replaces run 8 at ' + head in text, text
"#,
    );
}

#[test]
fn red_main_freezes_land_except_a_head_bound_go_row() {
    python(
        r#"
import pathlib, sys, tempfile
from types import SimpleNamespace
from unittest.mock import patch
sys.path.insert(0, 'tools')
import merge_batch_land as land
head = 'a' * 40
state = 'main_red'
def admit(argv, **kwargs):
    assert argv[:5] == ['fixture-plangraph', 'main-state', '--repo', 'o/r', '--admit'], argv
    assert argv[5:] in ([], ['--exception', 'EXCEPTION:main-red-fix']), argv
    allowed = state == 'green' or (state == 'main_red' and len(argv) == 7)
    return SimpleNamespace(returncode=0 if allowed else 3, stderr='' if allowed else state)

with (patch.dict(land.os.environ, PLANGRAPH_BIN='fixture-plangraph'),
      patch.object(land.subprocess, 'run', side_effect=admit), tempfile.TemporaryDirectory() as tmp):
    path = pathlib.Path(tmp, 'GO')
    for text in ['', 'GO ' + head, 'GO ' + 'c' * 40 + ' EXCEPTION:main-red-fix', 'GO ' + head + ' EXCEPTION:main-red-fix-extra']:
        path.write_text(text)
        try:
            land.require_main_green('o/r', head, str(path))
            raise AssertionError('red main accepted: ' + text)
        except land.MergeBatchError as exc:
            assert 'main_red' in str(exc), str(exc)
    path.write_text('GO ' + head + ' EXCEPTION:main-red-fix')
    land.require_main_green('o/r', head, str(path))
    state = 'green'
    land.require_main_green('o/r', head, None)
    state = 'main_pending'
    try:
        land.require_main_green('o/r', head, None)
        raise AssertionError('pending main accepted')
    except land.MergeBatchError as exc:
        assert 'main_pending' in str(exc), str(exc)
"#,
    );
}

#[test]
fn rerun_audit_uploads_file_contents_to_a_comment() {
    python(
        r#"
import pathlib, sys
from unittest.mock import patch
sys.path.insert(0, 'tools')
import merge_batch_land as land
calls = []
def gh(*args):
    assert '-F' in args, 'body file must use --field; --raw-field sends a literal filename'
    payload = args[args.index('-F') + 1]
    assert payload.startswith('body=@')
    body = pathlib.Path(payload[len('body=@'):]).read_text()
    assert args[:4] == ('api', '--method', 'POST', 'repos/o/r/issues/7/comments')
    assert body.startswith('CI reruns')
    assert 'rust-windows' in body and 'attempt 2' in body
    calls.append(args)
with patch.object(land, 'gh_json', return_value=[]), patch.object(land, 'gh', side_effect=gh):
    land.record_reruns('o/r', 7, ['tests run 7 attempt 2: rust-windows'])
assert len(calls) == 1
"#,
    );
}

#[test]
fn prepush_only_skips_the_network_part_when_offline() {
    python(
        r#"
import runpy
from types import SimpleNamespace
from unittest.mock import patch
hook = runpy.run_path('tools/hooks/pre-push')
f = hook['commit_gate']
g = f.__globals__
clean = SimpleNamespace(returncode=0, stdout='', stderr='')
whitespace_clean = SimpleNamespace(returncode=0, stdout=b'', stderr=b'')
g['git'] = lambda *a: whitespace_clean
for response, expected in [(SimpleNamespace(returncode=1, stdout='', stderr='offline'), 0), (SimpleNamespace(returncode=0, stdout='invalid json', stderr=''), 1), (SimpleNamespace(returncode=0, stdout='[{"headRefOid": "bad"}]', stderr=''), 1)]:
    with patch.dict(g, git_out=lambda *a: 'b' * 40), patch.object(g['subprocess'], 'run', side_effect=[clean, response]):
        assert f('a' * 40) == expected
with patch.dict(g, git_out=lambda *a: 'b' * 40), patch.object(g['subprocess'], 'run', return_value=SimpleNamespace(returncode=1, stdout='bad trailers', stderr='')) as run:
    assert f('a' * 40) != 0
    assert run.call_count == 1
"#,
    );
}

#[test]
fn rerun_audit_does_not_trigger_an_edited_workflow_and_is_idempotent() {
    python(
        r#"
import pathlib, sys
from unittest.mock import patch
sys.path.insert(0, 'tools')
import merge_batch_land as land
comments, calls = [], []
def read(*args):
    assert args[0] == 'api' and '/issues/7/comments?' in args[1]
    return comments

def post(*args):
    assert args[:4] == ('api', '--method', 'POST', 'repos/o/r/issues/7/comments'), args
    assert '-F' in args
    payload = args[args.index('-F') + 1]
    body = pathlib.Path(payload[len('body=@'):]).read_text()
    assert 'run 7 attempt 2' in body and 'rust-windows' in body
    comments.append({'body': body})
    calls.append(args)
with patch.object(land, 'gh_json', side_effect=read), patch.object(land, 'gh', side_effect=post):
    land.record_reruns('o/r', 7, ['tests run 7 attempt 2: rust-windows'])
    land.record_reruns('o/r', 7, ['tests run 7 attempt 2: rust-windows'])
assert len(calls) == 1, calls
"#,
    );
}

#[test]
fn ci_uses_a_single_hashed_dependency_lock() {
    python(
        r#"
import pathlib, re, sys
sys.path.insert(0, 'tools')
from dell_ci_jobs import validate_requirements

lock = pathlib.Path('requirements-ci.txt').read_text()
flattened = validate_requirements(lock)
assert all('--hash=sha256:' in line for line in flattened.splitlines())
for untrusted in [
    'pytest>=9',
    'pytest==9.1.1',
    '--extra-index-url https://example.invalid/wheels',
    'pytest @ https://example.invalid/wheel.whl',
    'pytest==9.1.1 --hash=sha256:' + '1' * 64 + ' --index-url https://example.invalid',
]:
    try:
        validate_requirements(untrusted)
    except ValueError:
        pass
    else:
        raise AssertionError(untrusted)
for transitive in ('iniconfig', 'pluggy', 'greenlet', 'jsonschema-specifications', 'psycopg-binary'):
    assert re.search(rf'(?m)^{transitive}==', lock), transitive

workflow = re.sub(r'\\\n\s*', ' ', pathlib.Path('.github/workflows/tests.yml').read_text())
installs = re.findall(r'(?m)\bpip3?\s+install\s+(.+)$', workflow)
assert len(installs) == 4, installs
assert all(line.rstrip("'") == '--quiet --require-hashes --only-binary=:all: -r requirements-ci.txt' for line in installs), installs
"#,
    );
}
