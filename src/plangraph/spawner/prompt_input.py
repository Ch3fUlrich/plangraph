"""Resolve caller-owned spawn inputs without copying them to disk."""
from importlib import resources
from pathlib import Path
import hashlib
import json
import re
import os
import subprocess
import shlex
import shutil
import stat
from typing import Sequence

from plangraph.planner.routing import SpawnRefused
from plangraph.routing_errors import ParameterRefused

_REVIEW_GIT_TIMEOUT_S = 30


def checkout_env():
    """Keep Git bound to the requested checkout, not a hook's repository."""
    return {k: v for k, v in os.environ.items() if k not in (
        'GIT_DIR', 'GIT_WORK_TREE', 'GIT_INDEX_FILE', 'GIT_COMMON_DIR', 'GIT_OBJECT_DIRECTORY',
        'GIT_ALTERNATE_OBJECT_DIRECTORIES', 'GIT_CONFIG', 'GIT_CONFIG_PARAMETERS')
        and not k.startswith(('GIT_CONFIG_COUNT', 'GIT_CONFIG_KEY_', 'GIT_CONFIG_VALUE_'))}


def workspace_review(card, role):
    """A repository review with exact commits can use the disposable workspace."""
    card = card or {}
    return role == 'review' and (card.get('review_workspace') is True or (
        card.get('repository_review_required') is True and card.get('diff_ref') is not None))


def review_source_cwd(card, role, cwd=None):
    """An explicit cwd can move only if it names the review's source checkout."""
    card = card or {}
    diff = card.get('diff_ref')
    repo = diff.get('repo') if isinstance(diff, dict) else None
    paths = ([cwd] if cwd is not None else []) + ([card['cwd']] if 'cwd' in card else [])
    return (role == 'review' and isinstance(repo, str) and Path(repo).is_absolute()
            and bool(paths) and all(isinstance(path, str) and Path(path).is_absolute()
                                    and Path(path).resolve() == Path(repo).resolve() for path in paths))


def _review_git(repo, *args):
    return subprocess.check_output(['git', '-C', repo, *args], env=checkout_env(),
                                   stderr=subprocess.PIPE, encoding='utf-8', errors='replace',
                                   timeout=_REVIEW_GIT_TIMEOUT_S).strip()


def checkout_review(diff, checkout):
    """Materialize the transferred head in a disposable clone with no remote."""
    try:
        source = diff['repo']
        head = _review_git(source, 'rev-parse', '--verify', '--end-of-options', diff['head'] + '^{commit}')
        _review_git(source, 'clone', '--shared', '--no-checkout', '--', source, str(checkout))
        _review_git(checkout, 'checkout', '--detach', head)
        _review_git(checkout, 'remote', 'remove', 'origin')
        if _review_git(checkout, 'rev-parse', 'HEAD') == head:
            return head
    except (KeyError, OSError, ValueError, subprocess.SubprocessError, TypeError):
        pass
    raise SpawnRefused('review workspace could not check out the exact head')


_MAX_REVIEW_BUNDLE = 64 * 1024 * 1024
_MAX_ARCHIVE_RECEIPT_BYTES = 64 * 1024


def _open_review_file(path, *, private=False):
    if private and Path(path).is_symlink():
        raise OSError('review material is a symlink')
    fd = os.open(path, os.O_RDONLY | getattr(os, 'O_NOFOLLOW', 0) | getattr(os, 'O_NONBLOCK', 0))
    stream = os.fdopen(fd, 'rb')
    try:
        mode = os.fstat(fd).st_mode
        if not stat.S_ISREG(mode) or (private and os.name == 'posix' and mode & 0o077):
            raise OSError('review material is not a private regular file' if private else
                          'review material is not a regular file')
    except BaseException:
        stream.close()
        raise
    return stream


def _sha256_text(value):
    return isinstance(value, str) and re.fullmatch(r'[0-9a-f]{64}', value) is not None


def review_archive_preflight(checkout, diff, head, declaration):
    """Verify the worker-local archive against the controller-pinned producer receipt."""
    if (not isinstance(declaration, dict)
            or set(declaration) != {'archive', 'receipt', 'receipt_sha256', 'selectors'}
            or any(not isinstance(declaration[key], str) or not Path(declaration[key]).is_absolute()
                   for key in ('archive', 'receipt')) or not _sha256_text(declaration['receipt_sha256'])):
        raise SpawnRefused('invalid review archive declaration')
    selectors = declaration['selectors']
    if (not isinstance(selectors, list) or not 1 <= len(selectors) <= 64
            or any(not isinstance(selector, str) or not 1 <= len(selector) <= 256 for selector in selectors)
            or len(set(selectors)) != len(selectors)):
        raise SpawnRefused('invalid review archive selection')
    try:
        with _open_review_file(declaration['receipt'], private=True) as stream:
            body = stream.read(_MAX_ARCHIVE_RECEIPT_BYTES + 1)
        if len(body) > _MAX_ARCHIVE_RECEIPT_BYTES or hashlib.sha256(body).hexdigest() != declaration['receipt_sha256']:
            raise SpawnRefused('review archive receipt digest or size mismatch')
        receipt = json.loads(body)
        if (not isinstance(receipt, dict) or type(receipt.get('version')) is not int or receipt['version'] != 1
                or type(receipt.get('archive_builds')) is not int or receipt['archive_builds'] != 1
                or not all(isinstance(receipt.get(field), str) and receipt[field].strip()
                           for field in ('toolchain', 'nextest'))
                or not all(_sha256_text(receipt.get(field)) for field in (
                    'archive_sha256', 'binaries_metadata_sha256', 'cargo_metadata_sha256'))):
            raise SpawnRefused('malformed review archive producer receipt')
        if receipt.get('selectors') != selectors:
            raise SpawnRefused('review archive selection mismatch')
        if review_checkout_dirt(checkout, head) is not None:
            raise SpawnRefused('review archive does not bind the exact checkout')
        base = _review_git(checkout, 'rev-parse', '--verify', '--end-of-options', diff['base'] + '^{commit}')
        tree = _review_git(checkout, 'rev-parse', 'HEAD^{tree}')
        # A replay is only proof for the reviewed change when its base is an ancestor of the head.
        if subprocess.run(['git', '-C', checkout, 'merge-base', '--is-ancestor', base, head],
                          env=checkout_env(), capture_output=True,
                          timeout=_REVIEW_GIT_TIMEOUT_S).returncode != 0:
            raise SpawnRefused('review archive base is not an ancestor of the head')
        if (receipt.get('head'), receipt.get('base'), receipt.get('tree')) != (head, base, tree):
            raise SpawnRefused('review archive does not bind the exact checkout')
        replay = receipt.get('replay')
        if (not isinstance(replay, list) or len(replay) != len(selectors)
                or any(not isinstance(row, dict) or row.get('selector') != selector
                       or type(row.get('passed')) is not int or row['passed'] <= 0
                       or type(row.get('failed')) is not int or row['failed'] != 0
                       for selector, row in zip(selectors, replay))):
            raise SpawnRefused('review archive requires a positive replay for each selector')
        size = receipt.get('archive_size')
        with _open_review_file(declaration['archive'], private=True) as stream:
            before = os.fstat(stream.fileno())
            if (type(size) is not int or size <= 0 or before.st_size != size
                    or hashlib.file_digest(stream, 'sha256').hexdigest() != receipt['archive_sha256']):
                raise SpawnRefused('review archive digest or size mismatch')
            after = os.fstat(stream.fileno())
            if (before.st_size, before.st_mtime_ns) != (after.st_size, after.st_mtime_ns):
                raise SpawnRefused('review archive changed during verification')
    except SpawnRefused:
        raise
    except (OSError, KeyError, TypeError, ValueError, subprocess.SubprocessError) as exc:
        raise SpawnRefused(f'review archive evidence unavailable: {type(exc).__name__}') from None
    return dict(head=head, base=base, tree=tree, archive_sha256=receipt['archive_sha256'],
                archive_size=size, receipt_sha256=declaration['receipt_sha256'], selectors=selectors,
                binaries_metadata_sha256=receipt['binaries_metadata_sha256'],
                cargo_metadata_sha256=receipt['cargo_metadata_sha256'],
                passed=sum(row['passed'] for row in replay))


def require_review_shell(checkout, chosen, launch_env):
    if chosen.tool_mode in TOOLLESS_MODES:
        return
    from .clients import build_child_env
    from .host_ready import harness_path

    shell = 'cmd.exe' if os.name == 'nt' else 'sh'
    if chosen.harness == 'claude' and os.name != 'nt':
        from .claude_env import AGENT_SHELL
        shell = AGENT_SHELL[1]
    worker_path = harness_path(build_child_env(launch_env))
    path = os.pathsep.join(str(checkout / entry) for entry in worker_path.split(os.pathsep))
    if shutil.which(shell, path=path) is None:
        raise SpawnRefused('review shell unavailable in the worker launch environment')


def review_bundle_input(diff, directory, declaration, prompt):
    """Stage a declared bundle without opening the controller's registered source checkout."""
    if (not isinstance(declaration, dict)
            or not {'path', 'sha256', 'prompt_sha256'} <= set(declaration) <= {'path', 'sha256', 'prompt_sha256', 'origin'}
            or ('origin' in declaration and not re.fullmatch(r'[0-9a-f]{40}|[0-9a-f]{64}', str(declaration['origin'])))
            or not isinstance(declaration['path'], str) or not Path(declaration['path']).is_absolute()
            or any(not _sha256_text(declaration[name])
                   for name in ('sha256', 'prompt_sha256'))
            or any(not re.fullmatch(r'[0-9a-f]{40}|[0-9a-f]{64}', diff[rev]) for rev in ('base', 'head'))):
        raise ValueError('invalid review bundle declaration')
    if hashlib.sha256(prompt.encode('utf-8')).hexdigest() != declaration['prompt_sha256']:
        raise ValueError('review prompt digest mismatch')
    with _open_review_file(declaration['path']) as stream:
        data = stream.read(_MAX_REVIEW_BUNDLE + 1)
    if len(data) > _MAX_REVIEW_BUNDLE or hashlib.sha256(data).hexdigest() != declaration['sha256']:
        raise ValueError('review bundle digest or size mismatch')
    bundle = directory / 'review.bundle'
    fd = os.open(bundle, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(fd, 'wb') as stream:
        stream.write(data)
    _check_bundle_heads(bundle, diff)
    # `origin` is the default-branch tip the controller observed; the worker refuses a cached ref that differs.
    return [bundle], {name: declaration[name] for name in ('sha256', 'prompt_sha256', 'origin') if name in declaration}


def _check_bundle_heads(bundle, diff):
    listed = subprocess.check_output(['git', 'bundle', 'list-heads', str(bundle)],
                                     cwd=bundle.parent, env=checkout_env(), stderr=subprocess.PIPE,
                                     encoding='utf-8', timeout=_REVIEW_GIT_TIMEOUT_S)
    base = f"{diff['base']} refs/review/base"
    head = f"{diff['head']} refs/review/head"
    if set(listed.splitlines()) not in ({head}, {base, head}):
        raise ValueError('review bundle does not name the exact base and head')


def review_transfer_steps(checkout, directory, diff, bundled, proof):
    """Receive the bundle into the worker's existing object store and verify both pinned commits."""
    prepare = ['cd ' + shlex.quote(checkout)]
    steps = []

    def step(argv):
        prepare.append(shlex.join(argv))
        steps.append({'argv': argv})

    if bundled:
        bundle = directory + '/review.bundle'
        if proof:
            verify = """import hashlib, sys
bundle, bundle_hash, prompt, prompt_hash = sys.argv[1:]
for path, expected in ((bundle, bundle_hash), (prompt, prompt_hash)):
    with open(path, 'rb') as stream:
        if hashlib.file_digest(stream, 'sha256').hexdigest() != expected:
            sys.exit(1)
"""
            step(['python3', '-c', verify, bundle, proof['sha256'],
                  directory + '/prompt.txt', proof['prompt_sha256']])
        step(['git', 'bundle', 'verify', bundle])
        step(['git', 'fetch', '--no-write-fetch-head', '--no-tags', '--',
              bundle, 'refs/review/head'])
    for rev in ('base', 'head'):
        if bundled:
            step(['git', 'cat-file', '-e', diff[rev] + '^{commit}'])
        else:
            _ensure_commit(prepare, steps, diff[rev])
    return prepare, steps


def _ensure_commit(prepare, steps, sha):
    """Make ``sha`` present in the worker checkout, fetching it from origin when it is missing."""
    present = shlex.join(['git', 'cat-file', '-e', sha + '^{commit}'])
    fetch = ['git', 'fetch', '--no-write-fetch-head', '-q', 'origin', '--', sha]
    prepare.append(f'({present} || ({shlex.join(fetch)} && {present}))')
    steps.append({'ensure_commit': {'sha': sha, 'fetch_argv': fetch}})


def placement_transfer_steps(checkout, directory, sha, ref, staged):
    """Put ``sha`` under ``ref`` in the worker checkout.

    ``staged`` is the bundle of the commits no origin ref contains, or None when
    origin has ``sha``. The commits the bundle builds on come from origin.
    """
    prepare = ['cd ' + shlex.quote(checkout)]
    steps = []

    def step(argv):
        prepare.append(shlex.join(argv))
        steps.append({'argv': argv})

    for commit in staged['prerequisites'] if staged else [sha]:
        _ensure_commit(prepare, steps, commit)
    if staged:
        bundle = directory + '/' + staged['path'].name
        step(['git', 'bundle', 'verify', bundle])
        step(['git', 'fetch', '--no-write-fetch-head', '--no-tags', '--', bundle, staged['ref']])
    step(['git', 'cat-file', '-e', sha + '^{commit}'])
    step(['git', 'update-ref', ref, sha])
    return prepare, steps


def review_checkout_dirt(checkout, head):
    """Return why the disposable checkout is no longer clean, detached and pinned, or None."""
    checkout = Path(checkout)
    git_dir = checkout / '.git'
    env = dict(checkout_env(), GIT_OPTIONAL_LOCKS='0', GIT_NO_LAZY_FETCH='1')

    def git(*args):
        return subprocess.run(
            ['git', '-C', str(checkout), '--git-dir=.git', '--work-tree=.', '-c', 'core.fsmonitor=false', *args],
            env=env, stdin=subprocess.DEVNULL, capture_output=True, encoding='utf-8', errors='replace',
            timeout=_REVIEW_GIT_TIMEOUT_S)

    try:
        # The disposable clone owns its Git directory. Do not follow a replacement link or find a parent repo.
        if checkout.is_symlink() or git_dir.is_symlink() or not git_dir.is_dir():
            return 'checkout unreadable'
        at = git('rev-parse', '--verify', 'HEAD^{object}')
        if at.returncode or at.stderr:
            return 'checkout HEAD unreadable'
        if at.stdout.splitlines() != [head]:
            return 'HEAD moved off the pinned head'
        branch = git('symbolic-ref', '-q', 'HEAD')
        if branch.returncode == 0:
            return 'HEAD is attached to a branch'
        if branch.returncode != 1 or branch.stdout or branch.stderr:
            return 'checkout branch state unreadable'
        status = git('status', '--porcelain=v1', '-z', '--untracked-files=all', '--ignore-submodules=none')
        if status.returncode or status.stderr:
            return 'checkout status unreadable'
        if status.stdout:
            return 'working tree is not clean'
    except (OSError, subprocess.SubprocessError):
        return 'checkout unreadable'
    return None


def resolve_cwd(cwd, card):
    """Validate explicit checkout paths; never reinterpret a relative path."""
    card_cwd = (card or {}).get('cwd')
    values = [cwd] if cwd is not None else []
    if card and 'cwd' in card:
        values.append(card_cwd)
    checked = set()
    resolved = []
    for value in values:
        if not isinstance(value, str) or not Path(value).is_absolute():
            raise ParameterRefused('cwd must be an absolute path to an existing git checkout')
        if not Path(value).is_dir():
            raise ParameterRefused('cwd must name an existing directory')
        value = str(Path(value).resolve())
        resolved.append(value)
        if value in checked:
            continue
        try:
            inside, root, head = subprocess.check_output(['git', '-C', value, 'rev-parse',
                '--is-inside-work-tree', '--show-toplevel', '--verify', 'HEAD^{commit}'],
                text=True, encoding='utf-8', errors='replace', stderr=subprocess.DEVNULL,
                timeout=10, env=checkout_env()).strip().splitlines()
        except (OSError, ValueError, subprocess.SubprocessError):
            raise ParameterRefused('cwd must name a git checkout with a committed HEAD') from None
        if inside != 'true' or Path(root).resolve() != Path(value).resolve() or not head:
            raise ParameterRefused('cwd must name a git checkout root with a committed HEAD')
        checked.add(value)
    if len(set(resolved)) > 1:
        raise ParameterRefused('--cwd and card cwd disagree')
    return resolved[0] if resolved else None


def resolve_prompt(prompt: str | None, prompt_file: str | None) -> str:
    """Read UTF-8 (optionally BOM-prefixed), preserving the caller's text."""
    if prompt is not None and prompt_file is not None:
        raise SpawnRefused(f'prompt_input_conflict: {prompt_file}')
    if prompt is None and prompt_file is None:
        raise SpawnRefused('prompt_input_missing: give prompt or --prompt-file FILE')
    if prompt_file is None:
        return prompt
    path = Path(prompt_file)
    try:
        if not path.is_file():
            raise SpawnRefused(f'prompt_file_not_regular: {prompt_file}')
        with path.open(encoding='utf-8-sig', newline='') as source:
            text = source.read()
    except SpawnRefused:
        raise
    except UnicodeError:
        raise SpawnRefused(f'prompt_file_invalid_utf8: {prompt_file}') from None
    except (OSError, ValueError):
        raise SpawnRefused(f'prompt_file_unreadable: {prompt_file}') from None
    if not text.strip():
        raise SpawnRefused(f'prompt_file_empty: {prompt_file}')
    return text


# Role header and role skill of every spawned prompt (rule 3.57). The header words come
# from config/role_headers.json, which the Rust native writer embeds too.
_ROLE_KEY = {'implement': 'implement', 'fix': 'implement', 'review': 'review'}
_REPO_ROOT = Path(__file__).resolve().parents[3]


def _table() -> dict:
    return json.loads(resources.files('plangraph').joinpath('config/role_headers.json').read_text('utf-8'))


def agent_key(harness: str | None, leg_id: str | None = None) -> str:
    """Codex legs run through the opencode harness; their id says which agent they are."""
    if leg_id and leg_id.startswith('cx-'):
        return 'codex'
    return harness or 'opencode'


TOOLLESS_MODES = frozenset({'inline-only', 'prompt-only'})


def header(harness: str | None, role: str, leg_id: str | None = None, tool_mode: str | None = None) -> str | None:
    key = _ROLE_KEY.get(role)
    if key is None:
        return None
    if key == 'review' and tool_mode in TOOLLESS_MODES:
        key = 'review_inline'  # a toolless seat is never told to run tests or open files
    table = _table()
    name = agent_key(harness, leg_id)
    return table['roles'][key].format(agent=table['agents'].get(name, 'the ' + name + ' agent'))


def is_batch_brief(brief: str) -> bool:
    """Recognize the leading batch skill or the sections of a generated batch brief."""
    prefix = brief.splitlines()[:12]
    if any(a.strip() == '---' and b.strip() == 'name: batch-writer'
           for a, b in zip(prefix, prefix[1:])):
        return True
    return any(line == '# Items' for line in brief.splitlines()) and '\n# Run values' in brief


def skill_name(role: str, brief: str) -> str | None:
    key = _ROLE_KEY.get(role)
    if key == 'review':
        return 'review'
    if key == 'implement':
        return 'batch-writer' if is_batch_brief(brief) else 'implement'
    return None


def read_skill(name: str, cwd: str | None) -> str | None:
    """Skill text from origin/main of the run checkout or this repository; when neither has
    origin/main, the working-tree copy of the same file."""
    roots = [r for r in (cwd, str(_REPO_ROOT)) if r]
    for root in roots:
        try:
            proc = subprocess.Popen(['git', '-C', root, 'show', f'origin/main:skills/{name}/SKILL.md'],
                                    stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, env=checkout_env())
            out, _ = proc.communicate(timeout=30)
        except (OSError, subprocess.SubprocessError):
            continue
        if proc.returncode == 0 and out:
            return out.decode('utf-8')
    for root in roots:
        try:
            text = (Path(root) / 'skills' / name / 'SKILL.md').read_bytes().decode('utf-8')
        except (OSError, UnicodeDecodeError):
            continue
        if text:
            return text
    return None


_LEGACY_REVIEW_TOOLS_END = '\n<!-- PLANGRAPH NATIVE REVIEW TOOLS END -->\n=== ITEM CONTEXT\n'
_REVIEW_SKILL_OPEN = '[review-skill]\n'
_REVIEW_SKILL_CLOSE = '\n[/review-skill]\n\n'
_LEADING_TOOLS_BLOCK = re.compile(r'\s*\[tools-only\](?P<text>.*?)\[/tools-only\]\s*', re.DOTALL)


def split_tools_block(body: str) -> tuple[str, str]:
    """``(block, rest)``: the ``[tools-only]`` block at the very start of a review prompt (file-read and
    test-run instructions, where the native writer puts it) and the prompt after it. Marker text anywhere
    else (item criteria, a quoted finding) belongs to the brief and is never touched."""
    found = _LEADING_TOOLS_BLOCK.match(body)
    return (body[:found.end()].strip(), body[found.end():]) if found else ('', body)


def _tree_skill() -> str | None:
    try:
        return (_REPO_ROOT / 'skills' / 'review' / 'SKILL.md').read_bytes().decode('utf-8')
    except (OSError, UnicodeDecodeError):
        return None


def _without_review_skill(body: str, cwd: str | None) -> str:
    """Compatibility for standalone briefs that start with a complete, unframed skill."""
    for text in (read_skill('review', cwd), _tree_skill()):
        if text and body.startswith(text):
            return body[len(text):].lstrip('\n')
    return body


def compose(prompt: str, role: str, harness: str | None, cwd: str | None, leg_id: str | None = None,
            tool_mode: str | None = None) -> str:
    """header (naming the leg's tool mode), role skill byte-identical, then the brief; neither is added twice."""
    head = header(harness, role, leg_id, tool_mode)
    if head is None:
        return prompt
    body = prompt[len(head):].lstrip('\n') if prompt.startswith(head) else prompt
    # A toolless inline seat gets the inline rules from its header only: the review skill below
    # it demands test runs and file reads, and origin/main may serve a skill older than the header.
    inline_review = tool_mode in TOOLLESS_MODES and _ROLE_KEY.get(role) == 'review'
    block = ''
    if _ROLE_KEY.get(role) == 'review':
        block, body = split_tools_block(body)
        if block and body.startswith(_REVIEW_SKILL_OPEN):
            _, boundary, brief = body.partition(_REVIEW_SKILL_CLOSE)
            if not boundary:
                raise SpawnRefused('review_skill_boundary_missing')
            native = brief if inline_review else block + '\n\n' + body
            return head + '\n\n' + native
    if inline_review:
        _, boundary, context = body.partition(_LEGACY_REVIEW_TOOLS_END)
        if boundary and body.startswith('Role: independent reviewer;'):
            return head + '\n\n=== ITEM CONTEXT\n' + context
        body = _without_review_skill(body, cwd)
    name = None if inline_review else skill_name(role, body)
    skill = read_skill(name, cwd) if name else None
    if skill and not body.startswith(skill):
        body = skill + '\n' + body
    if block and not inline_review:
        body = block + '\n\n' + body
    return head + '\n\n' + body


def resolve_platform_launch(
    exe: str,
    argv: Sequence[str] = (),
    *,
    is_nt: bool,
) -> tuple[str, str | None]:
    """Resolve executable path and enforce Windows launch constraints (I11, I12)."""
    if not is_nt:
        return exe, None

    exe_path = Path(exe)
    ext = exe_path.suffix.lower()
    is_batch = ext in (".cmd", ".bat")

    if is_batch and exe_path.stem.lower() == "opencode":
        sibling = exe_path.parent / "node_modules" / "@opencode" / "cli" / "bin" / "opencode.exe"
        if sibling.is_file():
            exe = str(sibling)
            exe_path = sibling
            ext = exe_path.suffix.lower()
            is_batch = False

    is_opencode = exe_path.stem.lower() == "opencode"
    if not is_opencode:
        from plangraph.routing_support.clients import WINDOWS_ARGV_LIMIT, WINDOWS_BATCH_ARGV_LIMIT
        limit = WINDOWS_BATCH_ARGV_LIMIT if is_batch else WINDOWS_ARGV_LIMIT
        cmdline = subprocess.list2cmdline([exe, *argv])
        if len(cmdline) > limit:
            return exe, f"command_line_too_long: {len(cmdline)} chars"

    return exe, None
