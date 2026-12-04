"""Exercise preflight delegation through the production hook entry point."""
import io
from pathlib import Path
import runpy
import subprocess
import sys
from types import SimpleNamespace

import pytest
from test_hooks_prepush import HOOK, commit_file, commit_symlink, git


CHECKER = HOOK.parent.parent / "check_file_size.py"
POLICY_PATH = "tools/check_file_size.py"


@pytest.fixture
def size_gate(tmp_path, monkeypatch):
    monkeypatch.chdir(tmp_path)
    monkeypatch.delenv("FILESIZE_REQUIRE_BASE", raising=False)
    git(tmp_path, "init", "-qb", "main")
    hook = runpy.run_path(str(HOOK))
    scope = hook["file_size_gate"].__globals__
    # Model an installed checker with a lower checkout default.
    trusted = tmp_path.with_suffix(".trusted.py")
    trusted.write_text(CHECKER.read_text().replace("\nLIMIT = 1000\n", "\nLIMIT = 800\n"))
    monkeypatch.setitem(scope, "FILE_SIZE", trusted)
    return hook["file_size_gate"]


def test_trusted_file_size_gate_uses_each_pushed_tree(size_gate, tmp_path, capsys):
    commit_file(tmp_path, "source.py", "x\n" * 900)
    commit_file(tmp_path, "tools/hooks/pre-push", "raise RuntimeError('pushed hook ran')\n")
    main = commit_file(tmp_path, POLICY_PATH,
                       "LIMIT = 1000\nraise RuntimeError('pushed checker ran')\n")
    narrow = commit_file(tmp_path, POLICY_PATH, "LIMIT = 850\n")
    (tmp_path / POLICY_PATH).write_text("LIMIT = 700\n")

    assert size_gate(main) == 0
    assert size_gate(narrow) == 1
    assert "source.py: 900 lines > 850" in capsys.readouterr().err
    assert size_gate(main) == 0

    commit_file(tmp_path, POLICY_PATH, "LIMIT = 1000\n")
    over = commit_file(tmp_path, "source.py", "x\n" * 1001)
    assert size_gate(over) == 1
    assert "source.py: 1001 lines > 1000" in capsys.readouterr().err


@pytest.mark.parametrize("policy", ["LIMIT = 1001", "LIMIT = 1000000", "LIMIT = 0",
                                   "LIMIT = 1000 + 0", "LIMIT = True",
                                   "LIMIT = 1000\nLIMIT = 800", "LIMIT ="])
def test_trusted_file_size_gate_refuses_invalid_policy(size_gate, tmp_path, capsys, policy):
    head = commit_file(tmp_path, POLICY_PATH, policy + "\n")
    assert size_gate(head) == 1
    assert f"{POLICY_PATH}: invalid source limit" in capsys.readouterr().err


@pytest.mark.parametrize("policy", [
    "LIMIT = 1000\ndef local():\n    LIMIT = 1\n",
    "LIMIT = 1000\ndef local():\n    for LIMIT in range(1):\n        pass\n",
])
def test_trusted_file_size_gate_ignores_nested_limit_bindings(size_gate, tmp_path, policy):
    # Only a module-level assignment declares the source cap; a function-local
    # reuse of the name must not turn a valid policy into an invalid one.
    head = commit_file(tmp_path, POLICY_PATH, policy)
    assert size_gate(head) == 0


def test_trusted_file_size_gate_refuses_nonregular_policy(size_gate, tmp_path, capsys):
    commit_file(tmp_path, POLICY_PATH, "LIMIT = 1000\n")
    head = commit_symlink(tmp_path, POLICY_PATH, "LIMIT = 1000")
    assert size_gate(head) == 1
    assert f"{POLICY_PATH}: expected a regular file" in capsys.readouterr().err


def test_trusted_file_size_gate_keeps_old_limit_without_policy(size_gate, tmp_path, capsys):
    head = commit_file(tmp_path, "source.py", "x\n" * 801)
    assert size_gate(head) == 1
    assert "source.py: 801 lines > 800" in capsys.readouterr().err


def test_trusted_file_size_gate_keeps_docs_at_the_default_limit(size_gate, tmp_path, capsys):
    # The base raised docs to the same 1,000-line default as source; only the
    # explicit docs/SPAWNER.md cap is tighter.
    commit_file(tmp_path, POLICY_PATH, "LIMIT = 1000\n")
    commit_file(tmp_path, "source.py", "x\n" * 900)
    commit_file(tmp_path, "docs/SPAWNER.md", "x\n" * 728)
    head = commit_file(tmp_path, "README.md", "x\n" * 900)
    assert size_gate(head) == 0
    assert capsys.readouterr().err == ""
    head = commit_file(tmp_path, "docs/SPAWNER.md", "x\n" * 729)
    assert size_gate(head) == 1
    err = capsys.readouterr().err
    assert "README.md:" not in err
    assert "docs/SPAWNER.md: 729 lines > doc cap 728" in err


def test_trusted_file_size_gate_uses_original_git_objects(size_gate, tmp_path, capsys):
    commit_file(tmp_path, POLICY_PATH, "LIMIT = 1000\n")
    original = commit_file(tmp_path, "source.py", "x\n" * 1001)
    smaller = commit_file(tmp_path, "source.py", "x\n" * 900)
    git(tmp_path, "replace", original, smaller)
    assert size_gate(original) == 1
    assert "source.py: 1001 lines > 1000" in capsys.readouterr().err


@pytest.mark.parametrize('ref, fast, expected_fast', [
    ('topic', '1', False),
    ('phase/affected', '1', False),
    ('land/another-branch', '1', False),
    ('batch/example', '1', False),
    ('train/example', '1', True),
    ('land/train-example', '1', True),
    ('land/train-example', '0', False),
])
@pytest.mark.parametrize('result', [0, 1])
def test_hook_preflight_keeps_policy_context(tmp_path, monkeypatch, ref, fast, expected_fast, result):
    pushed_head = '1' * 40
    hook = runpy.run_path(str(HOOK))
    scope = hook['push_main'].__globals__
    # Checkout freshness has its own coverage; isolate preflight delegation.
    monkeypatch.setitem(scope, 'hook_checkout_status', lambda: 0)
    monkeypatch.setattr(sys, 'stdin', io.StringIO(
        f"refs/heads/local {pushed_head} refs/heads/{ref} {'0' * 40}\n"))
    monkeypatch.delenv('PREFLIGHT_SKIP', raising=False)
    monkeypatch.setenv('GIT_INDEX_FILE', 'caller-index')
    monkeypatch.setenv('GIT_DIR', 'caller-git-dir')
    monkeypatch.setenv('PREFLIGHT_FAST', fast)
    monkeypatch.setitem(scope, 'git_out', lambda *a: {
        ('rev-parse', '--show-toplevel'): str(tmp_path),
        ('rev-parse', '--local-env-vars'): 'GIT_DIR\nGIT_INDEX_FILE\n',
    }.get(a, ''))
    size_heads = []
    monkeypatch.setitem(scope, 'file_size_gate', lambda head: size_heads.append(head) or 0)
    expected_train = ref.startswith('land/train-')
    train_gates, commit_gates = [], []
    manifest = str(tmp_path / 'train-heads.txt')
    monkeypatch.setenv('PLANGRAPH_TRAIN_MANIFEST', manifest)
    monkeypatch.setitem(scope, 'train_gate',
                        lambda local_sha, manifest: train_gates.append((local_sha, manifest)))
    monkeypatch.setitem(scope, 'commit_gate',
                        lambda head, remote_ref='', remote_sha='', *, open_prs=True:
                        commit_gates.append((head, remote_ref, remote_sha, open_prs)) or 0)
    monkeypatch.setitem(scope, 'base_commit', lambda remote_sha, local_sha: 'base')
    monkeypatch.setitem(scope, 'affected_base_commit', lambda remote_sha, local_sha: 'affected-base')
    monkeypatch.setitem(scope, 'main_baselines', lambda local_sha: [])
    monkeypatch.setitem(scope, 'changelog_docs_warn', lambda base, head: None)
    worktrees = []

    def git(*args):
        if args[:2] == ('worktree', 'add'):
            assert args[2] == '--detach'
            assert args[4] == pushed_head
            root = Path(args[3])
            (root / 'tools').mkdir(parents=True)
            (root / 'tools/preflight.py').touch()
            (root / POLICY_PATH).write_text("raise RuntimeError('pushed checker ran')\n")
            (root / 'tools/check_new_code_lang.py').write_text('branch language gate\n')
            (root / 'tools/ast.py').write_text("raise RuntimeError('pushed module loaded')\n")
            worktrees.append(root)
        elif args[:2] == ('worktree', 'remove'):
            assert args[2:] == ('--force', str(worktrees[0]))
            worktrees.pop()
        return SimpleNamespace(returncode=0, stdout=b'')

    monkeypatch.setitem(scope, 'git', git)
    calls = []
    original_run = subprocess.run

    def run(command, **options):
        calls.append((command, options))
        policy_tools = Path(options['env']['PREFLIGHT_TOOLS_DIR'])
        trusted = policy_tools / CHECKER.name
        assert trusted.resolve() == CHECKER
        assert (options['cwd'] / POLICY_PATH).read_text() == "raise RuntimeError('pushed checker ran')\n"
        assert (policy_tools / 'check_new_code_lang.py').read_text() == 'branch language gate\n'
        probe = original_run([sys.executable, str(trusted), '--help'], **options,
                             capture_output=True, text=True)
        assert probe.returncode == 0, probe.stderr
        assert 'usage: check-file-size' in probe.stdout
        return SimpleNamespace(returncode=result)

    monkeypatch.setattr(subprocess, 'run', run)
    assert hook['push_main']() == result
    assert size_heads == [pushed_head]
    assert train_gates == ([(pushed_head, manifest)] if expected_train else [])
    assert commit_gates == [(pushed_head, f"refs/heads/{ref}", "0" * 40, not expected_train)]
    assert len(calls) == 1
    assert worktrees == []
    command, options = calls[0]
    assert Path(command[1]).name == 'preflight.py'
    assert command[command.index('--base') + 1] == 'affected-base'
    assert command[command.index('--scrub-base') + 1] == 'base'
    assert command[command.index('--head') + 1] == pushed_head
    assert ('--fast' in command) == expected_fast
    assert ('--lane' in command) == (not ref.startswith('phase/'))
    assert options['cwd'] != tmp_path
    assert Path(command[1]) == options['cwd'] / 'tools/preflight.py'
    assert not options['cwd'].exists()
    assert not Path(options['env']['PREFLIGHT_TOOLS_DIR']).exists()
    # Preserve policy context while isolating the pushed tree from hook-local Git state.
    assert 'GIT_INDEX_FILE' not in options['env']
    assert 'GIT_DIR' not in options['env']
    assert options['env']['PREFLIGHT_FAST'] == fast
    assert options['env']['PREFLIGHT_PYTHON'] == command[0]
