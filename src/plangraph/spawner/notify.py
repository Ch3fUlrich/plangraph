"""Durable completion inboxes and optional fleet transport adapters.

Sinks implement deliver(recipient, event). Consumers deduplicate on event_id.
Keeper delivery is an item-event outbox, not authorization to close an item.
"""
from __future__ import annotations

import functools
import json
import os
from pathlib import Path
import re
import shlex
import socket
import subprocess
import time
import urllib.error
import urllib.request
from contextlib import contextmanager

from .private_io import atomic_write_private


class _NoRedirectHandler(urllib.request.HTTPRedirectHandler):
    """Never follow a redirect: a 3xx answer is a failed delivery, not an ack.

    urlopen would otherwise turn an unacknowledged POST into a GET that ends
    on some 200 page and record keeper.delivered for an answer the keeper
    never gave. Raising here hands the 3xx to the caller as a failure.
    """
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        raise urllib.error.HTTPError(req.full_url, code,
            'keeper redirected: not an acknowledgement', headers, fp)


@contextmanager
def inbox_lock(path):
    """Serialize independent supervisors sharing an inbox, on both host types."""
    path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    fd = os.open(str(path) + '.lock', os.O_RDWR | os.O_CREAT, 0o600)
    with os.fdopen(fd, 'r+b') as lock:
        if os.name == 'nt':
            import msvcrt
            if os.fstat(fd).st_size == 0:
                lock.write(b'0')
                lock.flush()
            lock.seek(0)
            msvcrt.locking(fd, msvcrt.LK_LOCK, 1)
        else:
            import fcntl
            fcntl.flock(fd, fcntl.LOCK_EX)
        try:
            yield
        finally:
            if os.name == 'nt':
                lock.seek(0)
                msvcrt.locking(fd, msvcrt.LK_UNLCK, 1)
            else:
                fcntl.flock(fd, fcntl.LOCK_UN)


class FileInbox:
    def __init__(self, state):
        self.state = Path(state)

    def deliver(self, recipient, event):
        # Atomic replacement makes replay after a crash idempotent. Saves occur
        # synchronously in the supervisor; recipients have independent journals.
        path = self.state / 'inbox' / (recipient + '.jsonl')
        with inbox_lock(path):
            previous = path.read_text(encoding='utf-8') if path.exists() else ''
            if any(json.loads(line).get('idempotency_key', json.loads(line)['event_id']) ==
                   event.get('idempotency_key', event['event_id']) for line in previous.splitlines()):
                return
            atomic_write_private(path, previous + json.dumps(event) + '\n')


class CommandSink:
    def __init__(self, command):
        self.command = shlex.split(command)

    def deliver(self, recipient, event):
        subprocess.run(self.command + [recipient], input=json.dumps(event) + '\n',
                       text=True, encoding="utf-8", errors="replace", check=True, timeout=10, stdout=subprocess.DEVNULL)


class KeeperNotConfigured(ValueError):
    """Raised when live keeper delivery is unconfigured."""


class KeeperRefused(Exception):
    """The keeper answered a delivery with a 4xx refusal (``status``)."""

    def __init__(self, status, detail=''):
        super().__init__(f'keeper refused delivery: HTTP {status} {detail}'.strip())
        self.status = status


# Refusals that say nothing about the delivery itself and may clear on their own.
_TRANSIENT_REFUSALS = frozenset({401, 403, 408, 425, 429})


def refusal_is_final(directory, refusal, *, journal_name='keeper.refused'):
    """Whether a refused delivery is never sent again.

    A conflict (HTTP 409: the item no longer takes this record, e.g. it is done)
    is final at once; any other 4xx that is not transient is final when the same
    status repeats for this delivery (the first one is remembered in its journal).
    """
    if refusal.status == 409:
        return True
    if refusal.status in _TRANSIENT_REFUSALS:
        return False
    seen = Path(directory) / journal_name
    if seen.exists() and seen.read_text(encoding='utf-8').strip() == str(refusal.status):
        return True
    atomic_write_private(seen, f'{refusal.status}\n')
    return False


def settle_refusal(marker, recipient, refusal, *, final_statuses=()):
    """Mark a final refusal as delivered-as-refused (never resent); log a retryable one."""
    import logging
    log = logging.getLogger(__name__)
    marker = Path(marker)
    if refusal.status in final_statuses or refusal_is_final(
            marker.parent, refusal, journal_name=marker.with_suffix('.refused').name):
        atomic_write_private(marker, f'refused: HTTP {refusal.status}\n')
        log.warning('delivery to %s refused (HTTP %s): not retried', recipient, refusal.status)
    else:
        log.warning('delivery to %s refused (HTTP %s): will retry', recipient, refusal.status)


class KeeperSink:
    """Deliver through the keeper's idempotent run_recorded item-event API.

    The keeper deduplicates (item, run_id, phase), including after a local
    marker-write failure. Requires a spawner-role token; never logs its value.
    """
    def __init__(self, url=None, token_file=None):
        self.url = os.environ.get('PG_URL', '') if url is None else url
        self.token_file = os.environ.get('PG_TOKEN_FILE', '') if token_file is None else token_file

    def deliver(self, recipient, event):
        if not self.url or not self.token_file:
            raise KeeperNotConfigured('live keeper delivery requires PG_URL and PG_TOKEN_FILE (spawner identity)')
        if not event.get('item'):
            raise ValueError('live keeper delivery requires PLANGRAPH_SPAWN_ITEM or record item')
        token = Path(self.token_file).read_text(encoding='utf-8').strip()
        run = {'run_id': event['run_id'], 'phase': 'finished', 'rc': event['rc']}
        if event.get('run_kind') == 'native-codex' and event['event'] == 'REFUSED':
            run['native_launch_refusal'] = (event.get('reason') or 'native launch refused')[:512]
        payload = {'key': event['item'], 'run': run}
        self._post("record_run", payload, token)

    def _post(self, verb, payload, token):
        request = urllib.request.Request(self.url.rstrip('/') + '/v1/' + verb,
            data=json.dumps(payload).encode(), method='POST',
            headers={'Authorization': 'Bearer ' + token, 'Content-Type': 'application/json'})
        opener = urllib.request.build_opener(_NoRedirectHandler())
        try:
            with opener.open(request, timeout=10) as response:
                if not 200 <= response.status < 300:
                    raise RuntimeError('keeper did not acknowledge run completion')
                response.read()
        except urllib.error.HTTPError as exc:
            if 400 <= exc.code < 500:
                raise KeeperRefused(exc.code) from None
            raise

    def spawn_attempt(self, attempt):
        token = Path(self.token_file).read_text(encoding="utf-8").strip()
        self._post("record_spawn_attempt", attempt, token)

    def identity(self):
        """Read the authenticated Keeper principal used for a native launch."""
        return self._get("whoami", {})

    def item(self, key):
        return self._get("show", {"key": key, "fmt": "json"})

    def verify_writer_scope(self, parent, items):
        """Confirm that each added item is currently claimed by the launch principal."""
        if not self.url or not self.token_file:
            raise ValueError('Keeper credentials are required to check the writer scope')
        for key in items:
            item = self.item(key)
            if item.get('state') != 'claimed' or item.get('claimed_by') != parent:
                raise ValueError(f'{key} is not claimed by the native writer parent')


    def attempt_coverage(self, day):
        return self._get("spawn_attempt_coverage", {"day": day})

    def review_receipts(self, since, until):
        return self._get("review_receipts", {"since": since, "until": until})

    def _get(self, verb, query):
        from urllib.parse import urlencode
        token = Path(self.token_file).read_text(encoding='utf-8').strip()
        request = urllib.request.Request(
            self.url.rstrip('/') + '/v1/' + verb + '?' + urlencode(query),
            headers={'Authorization': 'Bearer ' + token})
        with urllib.request.build_opener(_NoRedirectHandler()).open(request, timeout=10) as response:
            return json.load(response)


    def admit_seat_verdict(self, record, cwd):
        """Pin the review target and round before the seat receives its prompt."""
        from .prompt_input import checkout_env

        key = record['item_key']
        request = record.setdefault('request', {})
        target = request.get('review_head') or 'HEAD'
        head = subprocess.check_output(
            ['git', 'rev-parse', '--verify', '--end-of-options', target + '^{commit}'],
            cwd=cwd, env=checkout_env(), timeout=10, text=True,
            encoding="utf-8", errors="replace").strip()
        token = Path(self.token_file).read_text(encoding='utf-8').strip()
        try:
            item = self.item(key)
            binding = dict(key=key, epoch=item['epoch'], round=item['round'],
                           head=head, seat_run=record['run_id'])
            message = urllib.request.Request(self.url.rstrip('/') + '/v1/admit_seat_verdict',
                data=json.dumps(binding).encode(), method='POST',
                headers={'Authorization': 'Bearer ' + token, 'Content-Type': 'application/json'})
            with urllib.request.build_opener(_NoRedirectHandler()).open(message, timeout=10) as response:
                if json.load(response) != binding:
                    raise ValueError('keeper did not acknowledge seat admission')
        except urllib.error.HTTPError as exc:
            raise KeeperRefused(exc.code, seat_refusal_detail(exc, token)) from None
        request['verdict_binding'] = binding


def seat_refusal_detail(response, token):
    """Read the bounded Keeper error document and mask credentials before reporting it."""
    from .env_redact import redact_output

    try:
        body = json.loads(response.read(8192))
    except (OSError, ValueError):
        return ''
    finally:
        response.close()
    if not isinstance(body, dict):
        return ''
    detail = ' '.join(body[key] for key in ('error', 'msg') if isinstance(body.get(key), str))
    if token:
        detail = detail.replace(token, '[REDACTED]')
    detail = ''.join(char if char.isprintable() else ' ' for char in redact_output(detail))
    return ' '.join(detail.split())[:400]


def _attempt_pending(marker):
    try:
        return marker.read_text(encoding="utf-8") == "not_launched\n"
    except FileNotFoundError:
        return True


def retry_spawn_attempts(state, runs, *, keeper=None, limit=25):
    """Deliver terminal snapshots newest-first so the backlog cannot delay fresh runs."""
    from plangraph.fleet_snapshot import _projection_binary

    keeper = keeper if keeper is not None else KeeperSink()
    if not keeper.url or not keeper.token_file:
        return []
    pending = {}
    findings = []
    for run in runs:
        run_id = run.get("run_id", "")
        # The terminal() function in attempt_outcome.rs owns the non-terminal status list.
        if (run.get("dry_run") or type(run.get("ended")) not in (int, float)
                or run.get("status") in (None, "queued", "running", "queue_claimed", "dry_run")
                or not isinstance(run_id, str) or not re.fullmatch(r"run-[A-Za-z0-9-]+", run_id)):
            continue
        marker = Path(state) / "runs" / run_id / "attempt.delivered"
        try:
            if _attempt_pending(marker):
                pending.setdefault(run_id, (run, marker))
        except (OSError, ValueError) as exc:
            findings.append(dict(rule="spawn-attempt-delivery", run_id=run_id, reason=type(exc).__name__))
    for run, marker in sorted(pending.values(), key=lambda pair: pair[0]["ended"], reverse=True)[:limit]:
        try:
            with inbox_lock(marker):
                if not _attempt_pending(marker):
                    continue
                if not run.get("host"):
                    run = dict(run, host=os.environ.get("PLANGRAPH_HOST") or socket.gethostname())
                result = subprocess.run([_projection_binary(), "project-spawn-attempt"],
                                        input=json.dumps(run, allow_nan=False), text=True,
                                        encoding="utf-8", errors="replace", capture_output=True, timeout=5)
                # attempt_outcome.rs reserves exit 3 for invalid snapshot contents.
                if result.returncode == 3:
                    atomic_write_private(marker, "unprojectable\n")
                    findings.append(dict(rule="spawn-attempt-delivery", run_id=run["run_id"],
                                         reason="unprojectable"))
                    continue
                result.check_returncode()
                attempt = json.loads(result.stdout)
                if attempt is None:
                    continue
                try:
                    keeper.spawn_attempt(attempt)
                except KeeperRefused as refusal:
                    settle_refusal(marker, f"keeper (attempt {run['run_id']})",
                                   refusal, final_statuses=(400, 422))
                    raise
                atomic_write_private(marker, "delivered\n")
        except (OSError, ValueError, RuntimeError, KeeperRefused, subprocess.SubprocessError) as exc:
            findings.append(dict(rule="spawn-attempt-delivery", run_id=run["run_id"],
                                 reason=type(exc).__name__))
            if isinstance(exc, (OSError, subprocess.TimeoutExpired)):
                break
    return findings


def deliver_verdict(directory, record, keeper):
    """Never let optional verdict delivery interrupt completion persistence."""
    if record.get('role') != 'review' or (Path(directory) / 'verdict.delivered').exists():
        return
    try:
        _deliver_verdict(directory, record, keeper)
    except Exception as exc:
        import logging
        logging.getLogger(__name__).warning('verdict delivery deferred: %s', type(exc).__name__)


def _verdict_outcome(directory, status, reason, **identity):
    journal = directory / 'verdict.json'
    previous = json.loads(journal.read_text()) if journal.exists() else {}
    if previous.get('status') in ('skipped', 'delivered'):
        atomic_write_private(directory / 'verdict.delivered', 'terminal\n')
        return
    attempts = previous.get('attempts', 0) + 1
    if status == 'retry' and attempts >= 3 and not (directory / 'verdict.payload.json').exists():
        status, reason = 'skipped', 'retry limit reached: ' + reason
    atomic_write_private(journal, json.dumps(dict(status=status, reason=reason, attempts=attempts, **identity)) + '\n')
    if status in ('skipped', 'delivered'):
        atomic_write_private(directory / 'verdict.delivered', status + '\n')


def _deliver_verdict(directory, record, keeper):
    """Independent, locked verdict outbox; refusal is auditable, I/O is retried."""
    if record.get('role') != 'review':
        return
    import contextlib
    import io
    import sys
    tools = Path(__file__).resolve().parents[3] / 'tools'
    if str(tools) not in sys.path:
        sys.path.insert(0, str(tools))
    from .item_key import valid_item
    directory = Path(directory)
    marker = directory / 'verdict.delivered'
    journal = directory / 'verdict.json'
    with inbox_lock(journal):
        if marker.exists():
            return
        if record.get('native_writer_run'):
            _verdict_outcome(directory, 'skipped', 'native writer review precedes Keeper seat admission',
                             **{field: record.get(field) for field in
                                ('native_writer_run', 'item_key', 'host', 'head_sha')})
            return
        def outcome(status, reason):
            _verdict_outcome(directory, status, reason)
        verifier_started = False
        try:
            import seat_verdict as seat
            if journal.exists() and json.loads(journal.read_text()).get('status') in ('skipped', 'delivered'):
                atomic_write_private(marker, 'terminal\n')
                return
            saved = (directory / 'verdict.payload.json').is_file()
            if journal.exists() and json.loads(journal.read_text()).get('status') == 'sending' and not saved:
                seat.mark_verdict_recovery(directory, 'legacy sending entry has no bound payload')
                outcome('skipped', 'ambiguous send, not retried')
                return
            key = record.get('item_key')
            if not valid_item(key):
                outcome('skipped', 'missing item key')
                return
            if (directory / 'evidence.json').exists() and not record.get('head_sha'):
                outcome('skipped', 'forward delivery requires record-derived evidence')
                return
            if saved:
                token_dir = os.environ.get('PG_REVIEWER_TOKEN_DIR')
                if not keeper or not keeper.url or not token_dir:
                    outcome('retry', 'keeper verdict transport not configured')
                    return
                rc = seat.send_saved_verdict(directory, key, keeper.url, Path(token_dir))
                outcome('delivered' if rc == 0 else 'retry' if rc == seat.EXIT_IO else 'skipped',
                        'stored verdict delivery exit ' + str(rc))
                return
            evidence, text = seat.evidence_from_record(directory)
            head = evidence.get('head_sha')
            if not isinstance(head, str) or len(head) != 40 or any(c not in '0123456789abcdefABCDEF' for c in head):
                raise ValueError('missing or invalid record head_sha')
            family = seat.model_family(evidence.get('served_model'))
            from plangraph.review.family import writer_key
            writers = sorted({writer_key(w) for w in record.get('given_writer_families') or []})
            if not family or not writers or family in writers or any(w not in seat.KNOWN_FAMILIES for w in writers):
                outcome('skipped', 'unwitnessed family or invalid/overlapping writer families')
                return
            if seat.parse_verdict(text)[0] is None:
                outcome('skipped', 'no parseable VERDICT line')
                return
            token_dir = os.environ.get('PG_REVIEWER_TOKEN_DIR')
            if not keeper or not keeper.url or not token_dir:
                outcome('retry', 'keeper verdict transport not configured')
                return
            item = keeper.item(key)
            rows = item.get('evidence', [])
            if not isinstance(rows, list) or any(not isinstance(row, dict) or
                    (row.get('verified') and row.get('kind') == 'commit+ci' and
                     not isinstance(row.get('ref'), dict)) for row in rows):
                raise ValueError('malformed item evidence')
            heads = [row.get('ref', {}).get('commit') for row in rows
                     if row.get('verified') and row.get('kind') == 'commit+ci']
            if item.get('key') != key or evidence['head_sha'] not in heads:
                outcome('skipped', 'missing or ambiguous item evidenced head')
                return
            if evidence['head_sha'] != heads[-1]:
                outcome('skipped', 'superseded head')
                return
            output = io.StringIO()
            atomic_write_private(journal, json.dumps(dict(status='sending',
                attempts=json.loads(journal.read_text()).get('attempts', 0) if journal.exists() else 0)) + '\n')
            with contextlib.redirect_stdout(output), contextlib.redirect_stderr(output):
                verifier_started = True
                rc = seat.main(['--key', key, '--seat-dir', str(directory),
                    '--writer-family', ','.join(writers), '--head', evidence['head_sha'],
                    '--token-dir', token_dir, '--url', keeper.url])
            if rc == 0:
                outcome('delivered', 'keeper acknowledged')
            else:
                outcome('retry' if rc == seat.EXIT_IO else 'skipped', 'seat verifier exit ' + str(rc))
        except ValueError as exc:
            outcome('skipped', str(exc))
        except Exception as exc:
            import logging
            logging.getLogger(__name__).warning('verdict delivery deferred: %s', type(exc).__name__)
            outcome('retry' if not verifier_started or (directory / 'verdict.payload.json').is_file() else 'skipped', type(exc).__name__)


SESSION_NAME = re.compile(r'[A-Za-z0-9][A-Za-z0-9._-]{0,127}')


def annotate_native(record, card):
    """Carry the native card's recipient into persistent run records."""
    if (card or {}).get('run_kind') == 'native-codex':
        record['run_kind'] = 'native-codex'
        parent = card.get('parent_session') or os.environ.get('PLANGRAPH_SPAWN_PARENT_SESSION')
        if isinstance(parent, str) and SESSION_NAME.fullmatch(parent):
            record['parent_session'] = parent


@functools.lru_cache(maxsize=1)
def fleet_hooks():
    """``tools/hooks/fleet_report.py``, the one home of the fleet inbox layout.

    Its ``state_dir``, ``inbox_name`` and ``append_inbox`` are what the session hooks
    (``fleet_inject``) read and write, so the spawner loads them instead of keeping a copy.
    """
    import importlib.util
    path = Path(__file__).resolve().parents[3] / 'tools' / 'hooks' / 'fleet_report.py'
    spec = importlib.util.spec_from_file_location('plangraph_fleet_report', path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def annotate_parent(record):
    """Fix the spawning session of a NEW record, once.

    The caller names it: the CLI ``--parent-session`` argument (passed on as PLANGRAPH_SPAWN_PARENT_SESSION,
    also the native card's field), else the caller's FLEET_SESSION_NAME (an MCP stdio server inherits its
    session's).
    Only the creating process runs this, so a later reader of the record never becomes its parent.
    Without a parent the record says so and the completion goes to the shared parent inbox only.
    """
    if 'parent_role' in record:
        return
    parent = (record.get('parent_session') or os.environ.get('PLANGRAPH_SPAWN_PARENT_SESSION')
              or os.environ.get('FLEET_SESSION_NAME'))
    if isinstance(parent, str) and SESSION_NAME.fullmatch(parent):
        try:
            record.update(parent_session=parent, parent_role=fleet_hooks().inbox_name(parent))
        except (OSError, ImportError) as exc:   # an installed package without the checkout's tools/hooks
            record.update(parent_session=parent, parent_role=None,
                          parent_warning='fleet inbox hooks unavailable (%s): shared parent inbox only' % type(exc).__name__)
        return
    record.update(parent_session=None, parent_role=None, parent_warning=(
        'no parent session (no --parent-session, PLANGRAPH_SPAWN_PARENT_SESSION or FLEET_SESSION_NAME): '
        'the completion goes to the shared parent inbox only'))


def spawn_command(*args):
    """A shell command line for the spawn CLI that works on this host.

    This checkout's executable ``tools/plangraph-spawn`` by absolute path (it puts ``src`` on
    sys.path itself), else ``plangraph-spawn`` on PATH, else the
    module form. The head is resolved once per process: every record save names it.
    """
    return ' '.join([_spawn_head(), *map(shlex.quote, args)])


@functools.lru_cache(maxsize=1)
def _spawn_head():
    tool = Path(__file__).resolve().parents[3] / 'tools' / 'plangraph-spawn'
    if os.access(tool, os.X_OK):
        return shlex.quote(str(tool))
    # A plain PATH scan: shutil.which takes a Windows-only branch whenever sys.platform says win32.
    if any(os.access(os.path.join(d, 'plangraph-spawn'), os.X_OK)
           for d in os.environ.get('PATH', '').split(os.pathsep) if d):
        return 'plangraph-spawn'
    return 'python3 -m plangraph.spawner.cli'


def completion_recipient(recipient, record):
    if recipient == 'parent' and record.get('run_kind') == 'native-codex':
        return record.get('parent_session') or recipient
    return recipient


def not_applicable(recipient, sink, event):
    """Why a completion sink has nothing to deliver for this event, else None."""
    if recipient == 'keeper' and isinstance(sink, KeeperSink) and not event.get('item'):
        return 'no item'
    if recipient == 'session' and not event.get('parent_role'):
        return 'no parent session'
    return None


#: fleet_inject shows only its own status keywords; the event name leads the line.
_FLEET_STATUS = {'DONE': 'DONE', 'FAILED': 'FAILED', 'REFUSED': 'FAILED', 'NEEDS_INPUT': 'BLOCKED'}
_LIMIT_MARKS = ('limit', '429', 'quota', 'exhausted', 'rate')


def next_action(event):
    """The one step the spawning session takes on this completion."""
    kind, run = event.get('event'), event['run_id']
    if kind == 'DONE':
        return 'review the head, then ' + (event.get('take_cmd') or 'take it')
    if kind == 'NEEDS_INPUT' and event.get('run_kind') == 'native-codex':
        return 'answer it: ' + spawn_command('resume', run, '--prompt-file', 'ANSWER_FILE')
    if kind == 'NEEDS_INPUT':   # resume serves native writers only (remote_ps.resume_run)
        return 'answer it: spawn the same card again with the answer added to the brief'
    why = ' '.join(str(event.get(k) or '') for k in ('reason', 'detail')).lower()
    if event.get('rc') == 4 or any(mark in why for mark in _LIMIT_MARKS):
        return 'spawn again: the route skips the limited leg (or wait for its reset)'
    if 'writer_no_changes' in why:
        return 'the writer left no commit: sharpen the brief and spawn again'
    if 'cancelled' in why:
        return 'none: the run was cancelled'
    return 'read ' + spawn_command('result', run) + ', then fix the brief or spawn again'


def fleet_line(event):
    """``<EVENT> <run> leg=<leg> reason=<reason (detail)>; next: <step>``, at most 300 characters."""
    kind = event.get('event')
    words = [kind, event['run_id']] + (['leg=' + event['leg']] if event.get('leg') else [])
    if kind == 'NEEDS_INPUT':
        question = event.get('question')
        text = question.get('text') if isinstance(question, dict) else question
        words.append('question=' + ' '.join(str(text or '').split())[:120])
    elif kind != 'DONE':
        reason = event.get('reason') or 'exit %s' % event.get('rc')
        detail = ' '.join(str(event.get('detail') or '').split())
        detail = detail[len(reason) + 1:].strip() if detail.startswith(reason + ':') else detail
        words.append('reason=' + reason + (' (%s)' % detail[:110] if detail else ''))
    elif event.get('head_sha'):
        words.append('head=' + event['head_sha'][:12])
    return (' '.join(words) + '; next: ' + next_action(event))[:300]


class SessionInbox:
    """The spawning session's fleet inbox, where its ``fleet_inject`` hook and resume-digest read.

    ``fleet_report.append_inbox`` writes the row (one O_APPEND write, so concurrent writers never
    interleave) to the file ``fleet_report.inbox_name`` names; the run's ``session.delivered``
    marker keeps a re-driven completion from appending twice.
    """
    def deliver(self, recipient, event):
        parent = event.get('parent_session') or event.get('parent_role')
        if not isinstance(parent, str) or not SESSION_NAME.fullmatch(parent):
            raise ValueError('session delivery needs a valid parent session')
        fleet_hooks().append_inbox(parent, {
            'ts': int(time.time()), 'from': 'spawner', 'to': event.get('parent_session'),
            'run_id': event['run_id'], 'turn': event.get('idempotency_key') or event['event_id'],
            'event': event.get('event'), 'status': _FLEET_STATUS.get(event.get('event'), '?'),
            'line': fleet_line(event)})


def reviewed_head(record):
    """The commit a review judges: its recorded head, else the card's diff_ref head (40 hex), else None."""
    request = record.get('request') if isinstance(record.get('request'), dict) else {}
    for value in (record.get('head_sha'), request.get('review_head')):
        if isinstance(value, str) and re.fullmatch(r'[0-9a-f]{40}', value):
            return value
    return None


def completion_ready(record):
    """Whether a real run ended and can publish completion."""
    return (record.get('ended') is not None and not record.get('dry_run')
            and record.get('status') not in ('running', 'stalled_no_leg', 'dry_run'))


def completion_event(record, cwd, spawner_checkout=False):
    """The completion of a terminal record; ``spawner_checkout``: ``cwd`` is the spawner's default, not the run's own."""
    from .runner import redact
    from .prompt_input import checkout_env
    native = record.get('run_kind') == 'native-codex'
    head = record.get('final_head') if native else (
        record.get('head_sha') if record.get('review_checkout') else None)
    launched = any(isinstance(a, dict) and a.get('status') != 'skipped' for a in record.get('attempts') or ())
    # A review that ran in a checkout of its own reports what it saw there; one in the spawner's
    # checkout, or one that never launched, reports the reviewed head, never the spawner's HEAD.
    borrowed = not native and record.get('role') == 'review' and head is None and (spawner_checkout or not launched)
    if borrowed:
        head = reviewed_head(record)
    if not native and head is None and not borrowed:
        try:
            head = subprocess.check_output(['git', 'rev-parse', 'HEAD'], cwd=cwd,
                                           text=True, encoding="utf-8", errors="replace", stderr=subprocess.DEVNULL,
                                           env=checkout_env(), timeout=10).strip()
        except (OSError, subprocess.SubprocessError):
            pass
    refused = native and record.get('status') == 'refused'
    rc = record.get('exit_code')
    if refused:
        rc = rc or 2
    reason = record.get('reason') or (record.get('error') if native or record.get('status') == 'refused' else None)
    tried = [a for a in record.get('attempts') or () if isinstance(a, dict) and a.get('status') != 'skipped']
    leg = record.get('chosen_leg') or (tried[-1].get('leg') if tried else None)
    detail = record.get('error') or (tried[-1].get('skip_reason') if tried else None)
    needs_input = record.get('status') == 'needs_input'
    event = redact(dict(event_id=record['run_id'] + ':completion', run_id=record['run_id'],
        idempotency_key=record['run_id'] + ':' + record['status'],
        event='NEEDS_INPUT' if needs_input else 'REFUSED' if refused else 'DONE' if rc == 0 else 'FAILED',
        rc=rc, head_sha=head, reason=reason,
        **({'question': record.get('question')} if needs_input else {}),
        leg=leg.get('id') if isinstance(leg, dict) else leg,
        detail=detail if detail != reason else None,
        **({'run_kind': 'native-codex', 'status': record['status']} if native else {}),
        **({'watchdog': record['watchdog']} if 'watchdog' in record else {}),
        parent_session=record.get('parent_session') if native or 'parent_role' in record
        else os.environ.get('PLANGRAPH_SPAWN_PARENT_SESSION'),
        parent_role=record.get('parent_role'),
        item=record.get('item') or (record.get('item_key') if native else None) or os.environ.get('PLANGRAPH_SPAWN_ITEM'),
        take_cmd=f'git cherry-pick {head}' if head else 'git log --oneline',
        discard_cmd=spawn_command('result', record['run_id']) + ' # discard: do not cherry-pick'))
    event['next'] = next_action(event)
    return event


def leg_refused_event(record, leg, reason):
    """One notify line per refused leg attempt (D-3605 a): run id, leg, reason."""
    from .runner import redact
    return redact(dict(event_id='%s:leg_refused:%s' % (record['run_id'], leg),
        idempotency_key='%s:leg_refused:%s' % (record['run_id'], leg),
        event='LEG_REFUSED', run_id=record['run_id'], leg=leg, reason=reason,
        parent_session=os.environ.get('PLANGRAPH_SPAWN_PARENT_SESSION'),
        item=record.get('item') or os.environ.get('PLANGRAPH_SPAWN_ITEM')))
