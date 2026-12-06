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


def test_two_shows_without_a_write_build_the_item_list_once(w, monkeypatch):
    calls = count_builds(monkeypatch)
    w.store.show(w.p("reader"), "demo:A")
    w.store.show(w.p("reader"), "demo:B")
    w.store.ready(w.p("reader"))
    assert len(calls) == 1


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


def test_six_thousand_items_answer_show_and_ready_under_a_second(tmp_path):
    world = World(tmp_path)
    try:
        for g in range(30):
            ids = [f"L{g}-{i}" for i in range(200)]
            world.store.create_items(world.p("router"), [defn(i) for i in ids]
                                     + [defn(f"G{g}", ids, kind="goal")])
        world.store.ready(world.p("reader"))      # the first read after a write builds the graph
        for read in (lambda: world.store.show(world.p("reader"), "demo:L0-1"),
                     lambda: world.store.ready(world.p("reader"))):
            started = time.monotonic()
            read()
            assert time.monotonic() - started < 1.0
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
    assert lines[1].endswith("principal=lateone")
