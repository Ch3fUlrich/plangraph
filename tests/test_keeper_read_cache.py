"""LE-KEEPER-READS-CPU-BOUND-RETRY-BACKLOG: reads reuse one hydrated item graph per committed generation."""
import time

import pytest

from keeper_util import World, defn, seed
from plangraph.keeper import store_support


@pytest.fixture
def w(tmp_path):
    world = World(tmp_path)
    seed(world, [("A", []), ("B", ["A"])])
    yield world
    world.close()


def count_builds(monkeypatch):
    calls = []
    real = store_support.SupportMixin._build_items

    def counting(self, deps):
        calls.append(1)
        return real(self, deps)

    monkeypatch.setattr(store_support.SupportMixin, "_build_items", counting)
    return calls


def test_reads_without_a_write_build_the_item_list_once(w, monkeypatch):
    calls = count_builds(monkeypatch)
    w.store.ready(w.p("reader"))
    w.store.ready(w.p("reader"))
    w.store.ready_data(w.p("reader"))
    w.store.blocked(w.p("reader"))
    assert len(calls) == 1


def test_show_on_read_views_builds_the_decision_clock_once(w, monkeypatch):
    from copy import copy
    from plangraph.keeper import store_context
    built = []

    class Counting(store_context._ClockReader):
        def __init__(self, *args, **kw):
            built.append(1)
            super().__init__(*args, **kw)

    monkeypatch.setattr(store_context, "_ClockReader", Counting)
    for _ in range(3):      # each committed read runs on a fresh copy of the store
        copy(w.store).show(w.p("reader"), "demo:A")
    assert len(built) == 1


def test_first_read_after_a_write_builds_once(w, monkeypatch):
    w.store.ready(w.p("reader"))
    w.store.create_items(w.p("router"), [defn("C", kind="goal")])
    calls = count_builds(monkeypatch)
    w.store.ready(w.p("reader"))
    w.store.ready(w.p("reader"))
    assert len(calls) == 1


def test_a_write_between_two_reads_is_seen(w):
    before = {i["key"] for i in w.store._all_items()}
    w.store.create_items(w.p("router"), [defn("C", kind="goal")])
    after = {i["key"] for i in w.store._all_items()}
    assert after == before | {"demo:C"}
    assert w.store.show(w.p("reader"), "demo:C")["state"] == "open"
    w.store.cancel(w.p("router"), "demo:C", "gone")
    assert w.store.show(w.p("reader"), "demo:C")["state"] == "cancelled"


def test_callers_cannot_poison_the_cache(w):
    first = w.store._all_items()
    first[0]["state"] = "poisoned"
    first[0]["depends_on"].append("x:y")
    again = w.store._all_items()
    assert again[0]["state"] != "poisoned" and "x:y" not in again[0]["depends_on"]
    w.store._dep_map().clear()
    assert w.store._dep_map()


def title_of(store, key):
    return next(i for i in store._all_items() if i["key"] == key)["title"]


def test_reads_inside_a_write_see_uncommitted_rows(w):
    w.store._all_items()
    with w.store._write():
        w.store.conn.execute("UPDATE items SET title='inside' WHERE key='demo:A'")
        assert title_of(w.store, "demo:A") == "inside"
    assert title_of(w.store, "demo:A") == "inside"


def test_a_rolled_back_write_leaves_committed_rows(w):
    w.store._all_items()
    with pytest.raises(RuntimeError):
        with w.store._write():
            w.store.conn.execute("UPDATE items SET title='gone' WHERE key='demo:A'")
            assert title_of(w.store, "demo:A") == "gone"
            raise RuntimeError
    assert title_of(w.store, "demo:A") != "gone"


def test_six_thousand_items_warm_show_and_ready_rebuild_nothing_and_query_constant(tmp_path, monkeypatch):
    """On 6k items a warm show or ready builds no item list and runs as many statements as on 6.2k items."""
    from test_keeper_snapshot_setbased import _Counting
    world = World(tmp_path)
    reads = {"show": lambda: world.store.show(world.p("reader"), "demo:L0-1"),
             "ready": lambda: world.store.ready(world.p("reader"))}

    def warm_counts():
        world.store.ready(world.p("reader"))      # the first read after a write builds the graph
        calls = count_builds(monkeypatch)
        original = world.store.conn
        world.store.conn = counter = _Counting(original)
        counts = {}
        try:
            for name, read in reads.items():
                counter.n = 0
                read()
                counts[name] = counter.n
        finally:
            world.store.conn = original
        assert calls == []
        return counts

    def add_layer(g):
        ids = [f"L{g}-{i}" for i in range(200)]
        world.store.create_items(world.p("router"), [defn(i) for i in ids]
                                 + [defn(f"G{g}", ids, kind="goal")])

    try:
        for g in range(30):
            add_layer(g)
        counts = warm_counts()
        add_layer(30)
        assert warm_counts() == counts
    finally:
        world.close()


def test_request_timing_line_names_the_principal(capsys):
    import threading
    from plangraph.keeper import timing
    with timing.RequestTimer(threading.Lock(), "read", verb="show", principal="l1main"):
        pass
    with timing.RequestTimer(threading.Lock(), "read", verb="show"):
        timing.note_principal("late one")
    lines = [line for line in capsys.readouterr().err.splitlines() if "request_timing" in line]
    assert lines[0].endswith("principal=l1main")
    assert lines[1].endswith("principal=late_one")


def test_a_write_through_a_second_store_is_seen_by_a_cached_read(w):
    """The projector commits through its own Store: the first store must not serve its cache."""
    from plangraph.keeper import db
    from plangraph.keeper.store import Store
    other = Store(db.open_db(w.path, create=False, backend=None), clock=w.clock, verifiers=w.verifiers)
    try:
        assert "demo:C" not in {i["key"] for i in w.store._all_items()}   # warm the first store's cache
        other.create_items(w.p("router"), [defn("C", kind="goal")])
        assert "demo:C" in {i["key"] for i in w.store._all_items()}
        other.cancel(w.p("router"), "demo:C", "gone")
        assert next(i for i in w.store._all_items() if i["key"] == "demo:C")["state"] == "cancelled"
    finally:
        other.conn.close()


def test_concurrent_reads_after_a_write_share_one_build(w, monkeypatch):
    import threading
    w.store.ready(w.p("reader"))
    w.store.create_items(w.p("router"), [defn("C", kind="goal")])
    calls = []

    def slow_build(self, deps):
        calls.append(1)
        time.sleep(.2)          # hold the builder so the other readers pile up behind it
        return [{"key": "demo:X"}]

    monkeypatch.setattr(store_support.SupportMixin, "_item_stamp", lambda self: ("fixed",))
    monkeypatch.setattr(store_support.SupportMixin, "_build_dep_map", lambda self: {})
    monkeypatch.setattr(store_support.SupportMixin, "_build_items", slow_build)
    seen = []
    threads = [threading.Thread(target=lambda: seen.append(w.store._cached_graph()[0])) for _ in range(6)]
    for t in threads:
        t.start()
    for t in threads:
        t.join()
    assert len(calls) == 1 and len(seen) == 6


def test_second_store_state_moves_with_equal_weight_are_seen_under_a_frozen_clock(w):
    """A same-second move between two states of equal weight (parked -> failed) moved no stamp component at 88d415367."""
    from plangraph.keeper import db
    from plangraph.keeper.store import Store
    other = Store(db.open_db(w.path, create=False, backend=None), clock=w.clock, verifiers=w.verifiers)
    try:
        def state(key):
            return next(i for i in w.store._all_items() if i["key"] == key)["state"]
        assert state("demo:A") == "open"
        # Same second as the creation of the rows, same count of items: only the state differs.
        for key, new in (("demo:A", "parked"), ("demo:A", "failed")):
            other.conn.execute("BEGIN IMMEDIATE")
            other.conn.execute("UPDATE items SET state=? WHERE key=?", (new, key))
            other.conn.execute("COMMIT")
            assert state(key) == new
    finally:
        other.conn.close()
