"""Exercise the keeper event head over HTTP."""
from contract_world import claim, err, head, make_plan, need, ok, uid


def test_head_moves_only_on_successful_writes(kp):
    plan = make_plan(kp)
    base = head(kp)
    kp.get("/v1/ready", "reader")
    kp.get("/v1/snapshot", "reader")
    assert head(kp) == base                                   # reads
    err(kp.post("claim", "reader", {"key": plan.key}), 403, "forbidden")
    assert head(kp) == base                                   # refusals
    epoch = claim(kp, plan.key)
    seq, digest = head(kp)
    assert seq == base[0] + 1 and digest != base[1]           # claim = one event
    ok(kp.post("heartbeat", "worker1", {"key": plan.key, "epoch": epoch}))
    assert head(kp)[0] == seq                                  # a heartbeat appends no event


def test_event_count_per_verb(kp):
    need(kp, "decisions")
    tag = uid()
    start = head(kp)[0]
    items = [{"project": "demo", "id": f"{n}-{tag}", "kind": k, "title": f"{n} {tag}", "done_criteria": "c",
              "note": "no deploy needed: contract fixture", "depends_on": [] if n == "A" else [f"A-{tag}"], "evidence_kinds": ["any"]}
             for n, k in (("A", "lane"), ("G", "goal"))]
    ok(kp.post("create_items", "router", {"items": items}))
    assert head(kp)[0] == start + 2                            # one item_created per item
    key = f"demo:A-{tag}"
    seq = head(kp)[0]
    for step, delta in (
            (lambda: kp.post("set_priority", "router", {"key": key, "n": 2}), 1),
            (lambda: kp.post("edit_definition", "router", {"key": key, "fields": {"title": "t2"}}), 1)):
        step()
        assert head(kp)[0] == seq + delta
        seq += delta
    epoch = claim(kp, key)
    assert head(kp)[0] == seq + 1
    ok(kp.post("add_evidence", "worker1", {"key": key, "epoch": epoch, "kind": "decision",
                                            "ref": {"id": "D-1"}}))
    ok(kp.post("submit", "worker1", {"key": key, "epoch": epoch}))
    assert head(kp)[0] == seq + 3
    ok(kp.post("verdict", "reviewer1", {"key": key, "ok": True}))
    assert head(kp)[0] == seq + 5                              # review_verdict + review_passed
