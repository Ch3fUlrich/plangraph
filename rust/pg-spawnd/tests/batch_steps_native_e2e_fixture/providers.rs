use pg_worker_core::executable_test_support::write_private_executable;
use std::path::Path;

pub(super) fn install(bin: &Path, python: &Path) {
    let script = format!("#!{}\n{PROVIDERS}", python.display());
    for name in [
        "git",
        "pg",
        "codex",
        "plangraph",
        "review",
        "gh",
        "provider",
    ] {
        write_private_executable(bin.join(name), &script);
    }
    write_private_executable(
        bin.join("df"),
        "#!/bin/sh\nprintf 'fixture 0 0 10485760 0%% /\\n'\n",
    );
    write_private_executable(
        bin.join("fake-fast-checks"),
        concat!(
            "#!/bin/sh\nset -eu\n",
            include_str!("../fixtures/fake-plangraph-fast-checks.txt")
        ),
    );
}

// Each executable ends at the actual subprocess boundary. Git transport is file-only,
// and even the simulated push is recorded without invoking Git's push command.
const PROVIDERS: &str = r#"
import json, os, shutil, signal, subprocess, sys
from pathlib import Path

tool = Path(sys.argv[0])
root = tool.parent.parent
args = sys.argv[1:]
git = shutil.which('git', path=os.defpath)
os.environ['GIT_ALLOW_PROTOCOL'] = 'file'
os.environ['GIT_CONFIG_NOSYSTEM'] = '1'
os.environ['GIT_CONFIG_GLOBAL'] = os.devnull
os.environ['GIT_CONFIG_SYSTEM'] = os.devnull

def log(name, **fields):
    with (root/'events').open('a') as trace:
        print(json.dumps(dict(event=name, **fields)), file=trace)

def out(*argv):
    return subprocess.check_output([git, *argv], text=True).strip()

if tool.name == 'git':
    offset = 2 if args[0] == '-C' else 0
    if args[offset] == '--no-replace-objects':
        offset += 1
    verb = args[offset]
    if verb == 'push':
        log('push', argv=args)
        sys.exit(0)
    if verb in ('fetch', 'ls-remote'):
        args = ['-c', f'url.{(root/"mirror.git").as_uri()}.insteadOf=https://example.invalid/demo/repo.git', *args]
    os.execv(git, [git, *args])

if tool.name == 'pg':
    grants = [('demo:ONE', 7), ('demo:TWO', 13)]
    verb, flag, *values = args
    assert flag == '--json', args
    if verb == 'claim-batch':
        assert values == [key for key, _ in grants], args
        log('claim', key=os.environ['PG_IDEMPOTENCY_KEY'])
    else:
        assert verb == 'heartbeat-batch', args
        assert values == [part for key, epoch in grants for part in ('--claim', key, str(epoch))], args
        log('heartbeat')
    print(json.dumps(dict(results=[dict(key=key, epoch=epoch, lease_until='2099-01-01T00:00:00Z')
        for key, epoch in grants])))
elif tool.name == 'codex':
    assert args[0] == 'exec', args
    session = 'fixture-native-session'
    prompt = sys.stdin.read().strip()
    fixing = 'resume' in args
    file = Path('writer.txt')
    if fixing:
        assert args[args.index('resume') + 1] == session, args
        brief = Path(json.loads(prompt.removeprefix('Read follow-up brief at ')))
        previous = out('rev-parse', 'HEAD')
        assert brief.parent == Path.cwd().parent and brief.stat().st_mode & 0o777 == 0o600
        assert f'Open findings for {previous}' in brief.read_text()
        assert 'HIGH writer.txt:1 - correct the fixture value' in brief.read_text()
        assert file.read_text() == 'draft\n'
    else:
        assert 'fixture prompt' in prompt and not file.exists(), prompt
    file.write_text('corrected\n' if fixing else 'draft\n')
    out('add', 'writer.txt')
    out('-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid',
        'commit', '-m', 'fix' if fixing else 'write', '-m', 'Writer: codex/gpt-6.2-sol')
    log('fix' if fixing else 'write', head=out('rev-parse', 'HEAD'), session=session)
    print(json.dumps(dict(type='thread.started', thread_id=session)))
    print(json.dumps(dict(type='turn.completed', usage=dict(input_tokens=1, output_tokens=1))))
elif tool.name == 'plangraph':
    if args == ['landing', 'journal']:
        row = json.load(sys.stdin)
        assert row['action'] == 'stage' and row['repo'] == 'demo/repo', row
        log('journal', row=row)
    else:
        subprocess.run([str(tool.with_name('fake-fast-checks')), *args], check=True)
        log('checks', head=out('rev-parse', 'HEAD'))
elif tool.name == 'review':
    def flag(name):
        return args[args.index(name) + 1]
    assert 'spawn' in args and flag('--role') == 'review' and '--no-fallthrough' in args, args
    assert flag('--exclude-family') == 'openai', args
    card = json.loads(flag('--card'))
    assert card['native_writer_run'] == 'run-fixture' and card['review_workspace'], card
    diff = card['diff_ref']
    head = diff['head']
    contents = out('show', f'{head}:writer.txt')
    assert contents in ('draft', 'corrected'), contents
    fixed = contents == 'corrected'
    prompt = Path(flag('--prompt-file')).read_text()
    assert diff['base'] == out('rev-parse', f'{head}^')
    finding = 'HIGH writer.txt:1 - correct the fixture value'
    assert (finding in prompt) == fixed, prompt
    run_id = 'run-reviewfixed' if fixed else 'run-reviewfirst'
    verdict = 'ACCEPT' if fixed else 'REQUEST_CHANGES'
    summary = 'FILES READ: writer.txt\nTESTS: cargo test -p fixture — 1 passed' if fixed else finding
    text = f'{summary}\nHEAD: {head}\nVERDICT: {verdict}\n'
    directory = Path(flag('--state'))/'runs'/run_id
    directory.mkdir()
    live = directory/'live.log'
    live.write_text(json.dumps(dict(type='result', is_error=False, result=text))+'\n')
    log('review', head=head, base=diff['base'], verdict=verdict)
    print(json.dumps(dict(run_id=run_id, status='completed', head_sha=head, host='fixture-review', live_log=str(live),
        item_key=card['item_key'], chosen_leg=dict(id=flag('--leg'), harness='claude', tool_mode='tools'))))
elif tool.name == 'gh':
    assert args == ['pr', 'view', 'lane/fixture', '--json', 'number', '-q', '.number'], args
    log('pr')
    print(17)
elif tool.name == 'provider':
    request = json.load(sys.stdin)
    if 'batch_key' not in request:
        log('ci', request=request)
        print(json.dumps(dict(request, classification='green', run=314, attempt=2)))
    else:
        key = os.environ['PG_IDEMPOTENCY_KEY']
        joined = root/'joined'
        log('join', key=key, request=request)
        if not joined.exists():
            joined.write_text(key)
            # Lose the acknowledgement only after the fake train records the join.
            parent = os.getppid()
            assert Path(f'/proc/{parent}/exe').resolve(strict=True) == Path(os.environ['FIXTURE_DAEMON'])
            os.kill(parent, signal.SIGKILL)
        else:
            assert joined.read_text() == key
            print(json.dumps(dict(request, train='fixture-train', manifest='fixture-manifest')))
else:
    raise AssertionError(tool)
"#;
