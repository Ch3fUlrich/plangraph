"""Timing vectors: deterministic clocks, local SQLite, no HTTP sockets or sleeps."""
import io
import json
import re
import threading
from types import SimpleNamespace

import pytest

from keeper_util import Clock, World, seed
from plangraph.keeper import anchor, api, snapshot_io, snapshot_writer, timing
from plangraph.keeper.errors import Refused

PATTERN = re.compile(
    r"keeper: (request|writer|reaper|snapshot|changelog)_timing kind=(read|write|other)"
    r" wait_ms=\d+ hold_ms=\d+ build_ms=\d+ encode_ms=\d+ sign_ms=\d+"
    r" write_ms=\d+ tick_ms=\d+ record_ms=\d+ submit_ms=\d+ fleet_ms=\d+"
    r"(?: verb=[a-z_-]+ total_ms=\d+ query_ms=\d+ snapshot_write_ms=\d+(?: principal=\S+)?)?")


@pytest.fixture
def meter(monkeypatch):
    clock, out = Clock(0), io.StringIO()
    monkeypatch.setattr(timing, "clock", clock)
    monkeypatch.setattr(timing, "sys", SimpleNamespace(stderr=out))
    return clock, out


def lines(out):
    result = out.getvalue().splitlines()
    assert result and all(PATTERN.fullmatch(line) for line in result)
    return result


def test_request_really_held_lock(meter):
    clock, out = meter
    lock = threading.Lock()
    lock.acquire()
    acquiring = threading.Event()

    class Lock:
        def acquire(self):
            acquiring.set()
            lock.acquire()

        def release(self):
            clock.advance(.100)  # release overhead is not lock hold time
            lock.release()

    def request():
        with timing.RequestTimer(Lock(), "read"):
            clock.advance(.010)

    thread = threading.Thread(target=request)
    thread.start()
    assert acquiring.wait(2)
    clock.advance(.300)
    lock.release()
    thread.join(2)
    assert not thread.is_alive()
    assert "wait_ms=300 hold_ms=10" in lines(out)[0]


def test_fast_requests_report_verb_and_distinguish_io_from_lock_hold(meter):
    clock, out = meter
    with timing.RequestTimer(threading.Lock(), "read", verb="show"):
        timing.measured(part="query_ms")(lambda: clock.advance(.002))()
        with timing.outside_request_lock():
            clock.advance(.003)
    line = lines(out)[0]
    assert "hold_ms=2" in line
    assert "verb=show total_ms=5 query_ms=2 snapshot_write_ms=0" in line


def test_whoami_accounts_for_auth_wait_and_actual_holder(tmp_path, monkeypatch, capsys):
    from concurrent.futures import ThreadPoolExecutor
    from unittest.mock import Mock
    from test_keeper_api import call
    from test_keeper_snapshot_writer import _server, _until

    world = World(tmp_path, backend="sqlite")
    seed(world, [("A", [])])
    server = _server(tmp_path, world, debounce=0.02)
    lock, publication, writer = server.lock, server.snapshot_publication, server.snapshot_writer
    auth_wait, reacquire, publishing, release = (threading.Event() for _ in range(4))
    tick, waiting, captured = [0], {}, []
    acquire, publish = lock.acquire, snapshot_io._publish
    auth = Mock(wraps=api.auth.authenticate)

    def watch(*args, **kwargs):
        phase = kwargs.get("phase")
        if phase == "reacquire" and publishing.is_set():
            assert not publication.capture.locked() and not publication.lock.locked()
        if phase == "auth" or (phase == "reacquire" and publishing.is_set()):
            waiting[threading.get_ident()] = auth_wait if phase == "auth" else reacquire
        return acquire(*args, **kwargs)

    def clock():
        value = tick[0]
        barrier = waiting.pop(threading.get_ident(), None)
        if barrier is not None:
            barrier.set()
        return value

    def stall_publish(*args):
        if not publishing.is_set():
            publishing.set()
            assert release.wait(3)
        publish(*args)

    monkeypatch.setattr(timing, "ns_clock", clock)
    monkeypatch.setattr(api.auth, "authenticate", auth)
    monkeypatch.setattr(lock, "acquire", watch)
    try:
        with ThreadPoolExecutor(max_workers=2) as pool, monkeypatch.context() as patch:
            with timing.RequestTimer(lock, event="writer_timing"):
                future = pool.submit(call, server, "/v1/whoami", token=world.tok("reader"))
                assert auth_wait.wait(2) and not auth.called
                tick[0] = 2_500_000_000
            assert future.result(2)[0] == 200
            assert pool.submit(call, server, "/v1/whoami", token="PRIVATE_SENTINEL").result(2)[0] == 401
            writer.mark()
            assert _until(lambda: (captured.append(capsys.readouterr().err) or "snapshot_build" in captured[-1]))
            monkeypatch.setattr(snapshot_io, "_publish", stall_publish)
            monkeypatch.setattr(writer, "debounce_s", 30)
            patch.setattr(server, "snapshot_writer", None)
            claim = pool.submit(call, server, "/v1/claim", method="POST", token=world.tok("l1main"), body={"key": "demo:A"})
            assert publishing.wait(2)
            with timing.lock_scope(lock, "cancel"):
                writer.mark()
                release.set()
                assert reacquire.wait(2)
                pool.submit(writer.flush).result(2)
                tick[0] += 2_500_000_000
            assert claim.result(2)[0] == 200
        with lock:
            writer.mark()
            before = writer._gen, writer._written, writer._first, lock.depth()
            for operation in (writer.flush, writer.stop, lambda: snapshot_io.write_snapshot(server, server.system)):
                with pytest.raises(RuntimeError):
                    operation()
                assert not writer._halt and (writer._gen, writer._written, writer._first, lock.depth()) == before
        with timing.RequestTimer(lock), lock, pytest.raises(RuntimeError):
            snapshot_io.write_snapshot(server, server.system)
        with timing.RequestTimer(lock), world.store._write(), pytest.raises(RuntimeError):
            snapshot_io.write_snapshot(server, server.system)
        err = "".join(captured) + capsys.readouterr().err
        assert "keeper: lock_hold holder=writer hold_ms=2500\n" in err
        assert ("keeper: lock_wait phase=auth waiter=whoami wait_ms=2500 covered_ms=2500 "
                "coverage_bp=10000 overflow=0 holder=writer overlaps=writer:2500\n") in err
        assert ("keeper: lock_wait phase=auth waiter=whoami wait_ms=0 covered_ms=0 "
                "coverage_bp=10000 overflow=0 holder=none overlaps=-\n") in err
        assert ("keeper: lock_wait phase=reacquire waiter=claim wait_ms=2500 covered_ms=2500 "
                "coverage_bp=10000 overflow=0 holder=cancel overlaps=cancel:2500\n") in err
        assert re.search(r"^keeper: snapshot_build mode=automatic outcome=ok elapsed_ms=\d+ lock_hold_ms=0$",
                         err, re.M)
        assert "PRIVATE_SENTINEL" not in err
    finally:
        server.shutdown()
        server.server_close()
        world.close()


@pytest.mark.parametrize("missing_ns,covered,bp,overflow,holder", [
    (200_000_000, 1800, 9000, 0, "tie"),
    (200_900_003, 1799, 8995, 1, "cancel"),
])
def test_lock_wait_coverage_and_reported_millisecond_ties(missing_ns, covered, bp, overflow, holder):
    end = 2_000_900_000
    middle = missing_ns + 900_900_000
    evicted = 1 if overflow else 0
    spans = [(0, missing_ns - 2, "unclassified"), (missing_ns - 2, missing_ns, "read_audit"),
             (missing_ns, middle, "cancel"), (middle, end, "snapshot")]
    actual = timing._lock_wait_line("auth", "whoami", 0, end, spans, evicted)
    last = 900 if holder == "tie" else 899
    assert actual == (f"keeper: lock_wait phase=auth waiter=whoami wait_ms=2000 covered_ms={covered} "
                      f"coverage_bp={bp} overflow={overflow} holder={holder} "
                      f"overlaps=cancel:900,read_audit:0,snapshot:{last}")


@pytest.mark.parametrize("method", ["GET", "POST"])
def test_api_hold_includes_encode_write_and_no_payload(method, meter, monkeypatch, tmp_path):
    clock, out = meter
    sentinel = "PRIVATE_SENTINEL"
    world = World(tmp_path, backend="sqlite")
    try:
        handler = object.__new__(api.KeeperHandler)
        handler.path = f"/v1/{'show' if method == 'GET' else 'claim'}/{sentinel}?q={sentinel}"
        handler.server = SimpleNamespace(lock=threading.Lock(), store=world.store)
        handler._token = lambda: world.tok("reader")
        handler._read_body = lambda: {"key": sentinel, "text": sentinel}
        handler._read = lambda *args: ({"key": sentinel}, False)
        handler._write = lambda *args: {"key": sentinel}
        handler._snapshot = lambda *args: None
        responses = []

        def respond(status, payload):
            clock.advance(.125)  # encode
            responses.append((status, json.dumps(payload)))
            clock.advance(.125)  # write

        handler._json = respond
        handler._handle(method)
        assert responses == [(200, json.dumps({"key": sentinel}))]
        assert "wait_ms=0 hold_ms=250" in lines(out)[0]
        assert sentinel not in out.getvalue()
        out.close()
        handler._handle(method)
        assert responses[1] == responses[0]
        out = io.StringIO()
        timing.sys.stderr = out
        out.seek(0)
        out.truncate()
        with timing.RequestTimer(threading.Lock(), sentinel):
            clock.advance(1)
        assert out.getvalue() == ""  # kind is closed, never echoed
    finally:
        world.close()


def test_threshold_only_read_write_and_finally(meter):
    clock, out = meter
    for kind in ("read", "write", "other"):
        with timing.RequestTimer(threading.Lock(), kind):
            clock.advance(.249)
    assert len(lines(out)) == 1
    assert "kind=other" in lines(out)[0]
    lock = threading.Lock()
    with pytest.raises(ValueError, match="original"):
        with timing.RequestTimer(lock):
            raise ValueError("original")
    assert lock.acquire(blocking=False)
    lock.release()
    assert len(lines(out)) == 2


def test_snapshot_bytes_writer_parts_and_closed_stderr(meter, tmp_path, monkeypatch):
    clock, out = meter
    world = World(tmp_path, backend="sqlite")
    try:
        seed(world, [("A", [])])
        server = SimpleNamespace(store=world.store, system=world.p("system"),
                                 lock=threading.Lock(), config=SimpleNamespace(
                                     snapshot=tmp_path / "snapshot.json", signing_key=None))
        original = snapshot_io._atomic_write

        def write(path, body):
            clock.advance(.020)
            original(path, body)

        monkeypatch.setattr(snapshot_io, "_atomic_write", write)
        writer = snapshot_writer.SnapshotWriter(server, 0, 0)
        writer.mark()
        writer._attempt()
        assert writer._written == writer._gen == 1
        expected = server.config.snapshot.read_bytes()
        assert any("writer_timing" in line and "write_ms=20" in line for line in lines(out))
        assert not any("snapshot_timing" in line for line in lines(out))
        out.close()
        snapshot_io.write_snapshot(server, server.system)
        assert server.config.snapshot.read_bytes() == expected
        monkeypatch.setattr(timing, "_emit", lambda *a: (_ for _ in ()).throw(RuntimeError()))
        writer.mark()
        writer._attempt()
        assert writer._written == writer._gen == 2
        assert server.config.snapshot.read_bytes() == expected
        def broken_write(*args):
            raise OSError("original write")
        monkeypatch.setattr(snapshot_io, "_atomic_write", broken_write)
        with pytest.raises(OSError, match="original write"):
            snapshot_io.write_snapshot(server, server.system)
        with pytest.raises(ValueError, match="original"):
            with timing.RequestTimer(server.lock):
                raise ValueError("original")
        assert server.lock.acquire(blocking=False)
        server.lock.release()
    finally:
        world.close()


def test_reaper_tick_record_submit_and_changelog(meter, tmp_path, monkeypatch):
    clock, out = meter
    world = World(tmp_path, backend="sqlite")
    try:
        seed(world, [("A", [])])
        def append(*args):
            clock.advance(.300)
            return "ok"
        monkeypatch.setattr(anchor.anchord, "append", append)
        anchorer = anchor.Anchorer({"anchor_file": str(tmp_path / "anchor")},
                                  clock=lambda: 10000, last=None)
        assert anchorer.tick(world.conn) == "ok"
        line = next(line for line in lines(out) if "reaper_timing" in line)
        assert "tick_ms=300 record_ms=300 submit_ms=300" in line
        before = out.getvalue()
        world.store._changelog(0)
        assert out.getvalue() == before
    finally:
        world.close()


@pytest.mark.parametrize("event", ["snapshot_timing", "changelog_timing", "reaper_timing"])
@pytest.mark.parametrize("fast", [True, False])
def test_threshold_and_deferred_output(event, fast, meter, monkeypatch):
    clock, out = meter
    lock = threading.Lock()
    class CheckedOutput(io.StringIO):
        def write(self, text):
            assert not lock.locked()
            return super().write(text)
    checked = CheckedOutput()
    monkeypatch.setattr(timing.sys, "stderr", checked)
    if fast:
        timing.measured(event)(lambda: clock.advance(.249))()
        assert checked.getvalue() == ""
        return
    with timing.RequestTimer(lock):
        timing.measured(event)(lambda: clock.advance(.300))()
        assert checked.getvalue() == ""
    assert event in lines(checked)[0]
    assert "request_timing" in lines(checked)[1]


@pytest.mark.parametrize("failure", ["set", "reset", "get"])
def test_context_failures_do_not_escape_or_leak(failure, meter, monkeypatch):
    original = timing._parts
    class BrokenContext:
        def __getattr__(self, name):
            if name == failure:
                return lambda *a: (_ for _ in ()).throw(RuntimeError("instrumentation"))
            return getattr(original, name)
    monkeypatch.setattr(timing, "_parts", BrokenContext())
    lock = threading.Lock()
    with pytest.raises(ValueError, match="original"):
        with timing.RequestTimer(lock):
            timing.measured("snapshot_timing")(lambda: None)()
            raise ValueError("original")
    assert lock.acquire(blocking=False)
    lock.release()
    monkeypatch.setattr(timing, "_parts", original)
    original.set(None)


@pytest.mark.parametrize("sample", range(1, 6))
@pytest.mark.parametrize("body_error", [False, True])
def test_sample_failure_preserves_body_and_unlocks(sample, body_error, monkeypatch):
    calls, lock = 0, threading.Lock()
    def now():
        nonlocal calls
        calls += 1
        if calls == sample:
            raise RuntimeError("clock")
        return 0.0
    monkeypatch.setattr(timing, "_now", now)
    def body():
        with timing.RequestTimer(lock):
            assert timing.measured("snapshot_timing")(lambda: 42)() == 42
            if body_error:
                raise ValueError("original")
        return 42
    try:
        if body_error:
            with pytest.raises(ValueError, match="original"):
                body()
        else:
            assert body() == 42
    finally:
        assert lock.acquire(blocking=False)
        lock.release()


def test_context_set_failure_never_outputs_under_lock(meter, monkeypatch):
    clock, out = meter
    class BrokenContext:
        def get(self):
            return None
        def set(self, value):
            raise RuntimeError("set")
    monkeypatch.setattr(timing, "_parts", BrokenContext())
    with timing.RequestTimer(threading.Lock()):
        timing.measured("snapshot_timing")(lambda: clock.advance(.300))()
        assert out.getvalue() == ""
    assert out.getvalue() == ""


@pytest.mark.parametrize("sample", range(1, 5))
@pytest.mark.parametrize("body_error", [False, True])
def test_failed_clock_drops_dependent_lines(sample, body_error, meter, monkeypatch):
    clock, out = meter
    calls, lock = 0, threading.Lock()
    def now():
        nonlocal calls
        calls += 1
        if calls == sample:
            raise RuntimeError("clock")
        return calls * .300
    monkeypatch.setattr(timing, "clock", now)
    try:
        with timing.RequestTimer(lock):
            timing.measured("snapshot_timing", "build_ms")(lambda: None)()
            assert out.getvalue() == ""
            if body_error:
                raise ValueError("original")
    except ValueError as error:
        assert str(error) == "original"
    assert out.getvalue() == ""
    assert lock.acquire(blocking=False)
    lock.release()


@pytest.mark.parametrize("wait,hold,part", [(None, 500, 0), (500, None, 0), (500, 500, None)])
def test_emit_drops_none_values_before_any_arithmetic(wait, hold, part, meter):
    _, out = meter
    parts = {timing._fields[0]: part}
    for event, kind in (("snapshot_timing", "other"), ("writer_timing", "other")):
        timing._emit(event, kind, wait, hold, parts)
    assert out.getvalue() == ""


def test_emit_control_valid_values_write_and_none_parts_do_not(meter):
    _, out = meter
    timing._emit("writer_timing", "other", 1, 1, None)
    assert out.getvalue() == ""
    timing._emit("writer_timing", "other", 1, 1, {})
    assert "writer_timing" in lines(out)[0]


@pytest.mark.parametrize("error_type", [None, RuntimeError, TimeoutError])
def test_claim_authority_shares_only_inflight_lookup(monkeypatch, error_type):
    from concurrent.futures import ThreadPoolExecutor

    started, joined, finish = (threading.Event() for _ in range(3))
    key = ("work", object())
    value = object()
    error = error_type("authority lookup failed") if error_type else None
    original_timeout = timing.io_timeout

    def lookup():
        started.set()
        assert finish.wait(5)
        if error is not None:
            raise error
        return value

    def next_lookup():
        pytest.fail("follower ran a second authority lookup")

    def follower_timeout(seconds):
        joined.set()
        return original_timeout(seconds)

    with ThreadPoolExecutor(max_workers=2) as pool:
        leader = pool.submit(timing.share_inflight, key, lookup)
        try:
            assert started.wait(5)
            with timing.io_budget(0), pytest.raises(
                    Refused, match="claim preflight exceeded its deadline during authority refresh"):
                timing.share_inflight(key, next_lookup)
            assert not leader.done()
            monkeypatch.setattr(timing, "io_timeout", follower_timeout)
            follower = pool.submit(timing.share_inflight, key, next_lookup)
            assert joined.wait(5)
        finally:
            finish.set()
        for result in (leader, follower):
            if error is None:
                assert result.result(timeout=5) is value
            else:
                assert result.exception(timeout=5) is error

    fresh = object()
    assert timing.share_inflight(key, lambda: fresh) is fresh


def test_claim_authority_follower_uses_leaders_remaining_budget(monkeypatch):
    from concurrent.futures import ThreadPoolExecutor

    started, finish = threading.Event(), threading.Event()
    clock = Clock(0)
    monkeypatch.setattr(timing, "time", SimpleNamespace(monotonic=clock))
    original_wait = timing.wait

    def wait(pending, timeout):
        assert timeout == 29
        clock.advance(3)
        finish.set()
        return original_wait(pending, timeout=5)

    def lookup():
        started.set()
        assert finish.wait(5)
        assert clock() == 4
        return "index"

    def lead():
        with timing.io_budget(30):
            return timing.share_inflight("test-budget", lookup)

    monkeypatch.setattr(timing, "wait", wait)
    with ThreadPoolExecutor(max_workers=1) as pool:
        leader = pool.submit(lead)
        try:
            assert started.wait(5)
            clock.advance(1)
            with timing.io_budget(30):
                assert timing.share_inflight("test-budget", lambda: pytest.fail("duplicate")) == "index"
        finally:
            finish.set()
        assert leader.result(timeout=5) == "index"
