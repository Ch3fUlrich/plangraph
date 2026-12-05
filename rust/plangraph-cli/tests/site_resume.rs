//! `plangraph resume-digest --role`: parity cases of the router resume-digest Keeper
//! section (router/tests/test_resume_digest.py), same fixture shape and expected lines.
use chrono::{DateTime, Duration, TimeZone, Utc};
use plangraph_cli::site::resume::{card_claims, keeper_section, role_of, KeeperInput};
use serde_json::{json, Value};
use std::collections::BTreeMap;

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 10, 31, 8, 0, 0).unwrap()
}

fn ago(minutes: i64) -> String {
    (now() - Duration::minutes(minutes))
        .format("%Y-%m-%dT%H:%M:%SZ")
        .to_string()
}

/// The Python fixture's `item()`: open lane, priority 0, updated 600 minutes ago.
fn item(key: &str, extra: Value) -> Value {
    let (project, id) = key.split_once(':').unwrap();
    let mut v = json!({"project": project, "id": id, "key": key, "title": format!("title of {id}"),
        "kind": "lane", "state": "open", "priority": 0, "depends_on": [], "claimed_by": null,
        "owner": null, "operator": false, "waits_on_operator": false, "wait": null,
        "updated_at": ago(600), "lease_until": null});
    for (k, val) in extra.as_object().unwrap() {
        v[k] = val.clone();
    }
    if v["operator"] == json!(true) {
        v["waits_on_operator"] = json!(true);
    }
    v
}

fn page(items: Vec<Value>, role: &str, project: Option<&str>, card: Option<&str>) -> Vec<String> {
    page_snap(
        json!({"generated": ago(0), "items": items}),
        role,
        project,
        card,
    )
}

fn page_snap(snap: Value, role: &str, project: Option<&str>, card: Option<&str>) -> Vec<String> {
    keeper_section(&KeeperInput {
        snapshot: &snap,
        generated_fallback: now(),
        role,
        project,
        card,
        now: now(),
        stale_minutes: 30,
        aliases: &BTreeMap::from([("router-00".to_owned(), "routing".to_owned())]),
    })
}

#[test]
fn role_of_strips_the_counter_and_maps_aliases() {
    let none = BTreeMap::new();
    let aliases = BTreeMap::from([("router-00".to_owned(), "routing".to_owned())]);
    assert_eq!(role_of("build-L1-0412", &none), "build-L1");
    assert_eq!(role_of("build-L1-registry", &none), "build-L1-registry");
    assert_eq!(role_of("w-123", &none), "w-123");
    assert_eq!(role_of("router-00", &aliases), "routing");
    assert_eq!(role_of("router-00", &none), "router-00");
}

#[test]
fn held_items_by_claimed_by_or_owner_with_state_age_lease() {
    let sec = page(
        vec![
            item(
                "plangraph:H1",
                json!({"state": "claimed", "priority": 2, "claimed_by": "build-L1", "updated_at": ago(30), "lease_until": ago(-90)}),
            ),
            item(
                "plangraph:H2",
                json!({"state": "in_review", "priority": 10, "claimed_by": "lane-L1-alt", "owner": "build-L1", "updated_at": ago(180)}),
            ),
            item(
                "plangraph:H3",
                json!({"state": "claimed", "claimed_by": "build-L1", "updated_at": ago(40), "lease_until": ago(10)}),
            ),
            item(
                "plangraph:H4",
                json!({"state": "in_review", "claimed_by": "other-L1", "owner": "other-L1"}),
            ),
            item(
                "plangraph:H5",
                json!({"state": "done", "claimed_by": "build-L1"}),
            ),
            item(
                "plangraph:H6",
                json!({"state": "claimed", "claimed_by": "build-L1-registry"}),
            ),
            item(
                "plangraph:H7",
                json!({"state": "claimed", "claimed_by": "build-L1-0005", "updated_at": ago(60), "lease_until": ago(-5)}),
            ),
            item(
                "plangraph:H8",
                json!({"state": "in_review", "claimed_by": "build-L1", "owner": "someone-else", "updated_at": ago(50 * 60)}),
            ),
        ],
        "build-L1",
        None,
        None,
    );
    assert_eq!(sec[1], "held by build-L1 (claimed, in_review): 5");
    assert_eq!(
        sec[2..7],
        [
            "  plangraph:H1 claimed 30m lease 09:30Z p2",
            "  plangraph:H3 claimed 40m lease EXPIRED p0",
            "  plangraph:H7 claimed 1h00m lease 08:05Z p0",
            "  plangraph:H2 in_review 3h00m p10 cb:lane-L1-alt",
            "  plangraph:H8 in_review 2d p0 own:someone-else",
        ]
    );
}

#[test]
fn more_than_seven_held_items_are_counted_not_listed() {
    let items = (0..10)
        .map(|i| {
            item(
                &format!("p:K{i:02}"),
                json!({"state": "in_review", "claimed_by": "w", "updated_at": ago(i + 1)}),
            )
        })
        .collect();
    let sec = page(items, "w", None, None);
    assert_eq!(sec[1], "held by w (claimed, in_review): 10");
    assert_eq!(sec[9], "  +3 more held");
}

#[test]
fn the_router_holds_what_routing_00_holds() {
    let sec = page(
        vec![
            item(
                "plangraph:R1",
                json!({"state": "claimed", "claimed_by": "router-00", "updated_at": ago(5), "lease_until": ago(-30)}),
            ),
            item(
                "plangraph:R2",
                json!({"state": "in_review", "claimed_by": "lane-L1-alt", "owner": "router-00", "updated_at": ago(15)}),
            ),
            item(
                "plangraph:R3",
                json!({"state": "claimed", "claimed_by": "routing-x"}),
            ),
        ],
        "routing",
        Some("plangraph"),
        None,
    );
    assert_eq!(sec[1], "held by routing (claimed, in_review): 2");
    assert_eq!(sec[2], "  plangraph:R1 claimed 5m lease 08:30Z p0");
    assert_eq!(sec[3], "  plangraph:R2 in_review 15m p0 cb:lane-L1-alt");
}

#[test]
fn ready_items_follow_the_rules() {
    let dep = json!({"state": "done", "kind": "lane"});
    let snap = json!({"generated": ago(0), "aliases": {"autoos:OLD": "plangraph:NEW"}, "items": [
        item("plangraph:D1", dep.clone()), item("plangraph:D2", json!({})),
        item("plangraph:D3", json!({"state": "cancelled"})), item("plangraph:NEW", dep),
        item("plangraph:B", json!({"priority": 9, "depends_on": ["plangraph:D1"]})),
        item("plangraph:C", json!({"priority": 9, "depends_on": ["plangraph:D1", "plangraph:D2"]})),
        item("plangraph:D", json!({"priority": 7, "depends_on": ["plangraph:D3"]})),
        item("plangraph:E", json!({"priority": 7, "depends_on": ["autoos:OLD"]})),
        item("plangraph:F", json!({"priority": 7, "depends_on": ["plangraph:GHOST"]})),
        item("plangraph:G", json!({"priority": 10, "operator": true, "wait": "task"})),
        item("plangraph:H", json!({"priority": 10, "kind": "question", "operator": true, "wait": "answer"})),
        item("plangraph:I", json!({"state": "claimed", "priority": 10, "claimed_by": "x"})),
        item("server:J", json!({"priority": 10})),
        item("plangraph:K", json!({"priority": 6, "kind": "gate"})),
        item("plangraph:AA-MINE", json!({"priority": 5, "owner": "build-L1"})),
        item("plangraph:BB-FREE", json!({"priority": 5})),
        item("plangraph:ZZ-FREE", json!({"priority": 5})),
        item("plangraph:CC-OTHER", json!({"priority": 5, "owner": "other-L1"})),
        item("plangraph:BAD1", json!({"priority": 8, "depends_on": [{"x": 1}]})),
    ]});
    let sec = page_snap(snap, "build-L1", Some("plangraph"), None);
    let start = sec
        .iter()
        .position(|l| l.starts_with("ready in plangraph"))
        .unwrap();
    assert_eq!(sec[start], "ready in plangraph (top 8 of 8, 14 open):");
    let keys: Vec<&str> = sec[start + 1..]
        .iter()
        .map(|l| l.split_whitespace().nth(1).unwrap())
        .collect();
    assert_eq!(
        keys,
        [
            "plangraph:B",
            "plangraph:E",
            "plangraph:K",
            "plangraph:AA-MINE",
            "plangraph:BB-FREE",
            "plangraph:ZZ-FREE",
            "plangraph:CC-OTHER",
            "plangraph:D2"
        ]
    );
    assert_eq!(sec[start + 1], "  p9 plangraph:B title of B");
    assert_eq!(
        sec[start + 7],
        "  p5 plangraph:CC-OTHER own:other-L1 title of CC-OTHER"
    );
}

#[test]
fn ready_list_is_the_top_ten_by_priority() {
    let items = (0..25)
        .map(|i| item(&format!("p:L{i:02}"), json!({"priority": i % 7})))
        .collect();
    let sec = page(items, "w", Some("p"), None);
    let start = sec
        .iter()
        .position(|l| l.starts_with("ready in p"))
        .unwrap();
    assert_eq!(sec[start], "ready in p (top 10 of 25, 25 open):");
    assert_eq!(sec.len() - start - 1, 10);
    assert!(sec[start + 1].starts_with("  p6 "));
}

#[test]
fn project_comes_from_the_held_items_or_is_a_note() {
    let items = || {
        vec![
            item("alpha:READY", json!({})),
            item(
                "beta:X",
                json!({"state": "claimed", "claimed_by": "held-only"}),
            ),
            item("beta:READY2", json!({})),
        ]
    };
    assert!(page(items(), "held-only", None, None)
        .contains(&"ready in beta (top 1 of 1, 1 open):".to_owned()));
    assert!(page(items(), "orch", Some("alpha"), None)
        .contains(&"ready in alpha (top 1 of 1, 1 open):".to_owned()));
    assert!(page(items(), "nobody", None, None)
        .contains(&"note: no project known for nobody; no ready list".to_owned()));
}

#[test]
fn router_gets_operator_tasks_and_waiting_answers() {
    let mut items: Vec<Value> = [(3, 10), (10, 500), (10, 100), (0, 5), (3, 20), (6, 50), (0, 1)]
        .iter()
        .enumerate()
        .map(|(i, (p, m))| item(&format!("plangraph:OS-{i}"), json!({"kind": "operator_task", "operator": true, "wait": "task", "priority": p, "updated_at": ago(*m)})))
        .collect();
    items.push(item(
        "plangraph:OS-DONE",
        json!({"state": "done", "kind": "operator_task", "operator": true, "priority": 10}),
    ));
    items.push(item(
        "plangraph:Q1",
        json!({"kind": "question", "operator": true, "wait": "answer"}),
    ));
    items.push(item(
        "plangraph:Q2",
        json!({"kind": "question", "operator": true, "wait": "answer"}),
    ));
    items.push(item(
        "plangraph:Q3",
        json!({"state": "done", "kind": "question", "operator": true, "wait": "answer"}),
    ));
    items.push(item(
        "plangraph:T1",
        json!({"kind": "question", "operator": true, "wait": "task"}),
    ));
    let sec = page(items.clone(), "routing", Some("plangraph"), None);
    let i = sec
        .iter()
        .position(|l| l == "open operator_task: 7")
        .unwrap();
    let keys: Vec<&str> = sec[i + 1..i + 6]
        .iter()
        .map(|l| l.split_whitespace().nth(1).unwrap())
        .collect();
    assert_eq!(
        keys,
        [
            "plangraph:OS-2",
            "plangraph:OS-1",
            "plangraph:OS-5",
            "plangraph:OS-0",
            "plangraph:OS-4"
        ]
    );
    assert_eq!(sec[i + 6], "  +2 more");
    assert_eq!(sec[i + 7], "operator answers waiting: 2");
    let other = page(items, "build-L1", Some("plangraph"), None);
    assert!(!other
        .iter()
        .any(|l| l.starts_with("open operator_task") || l.starts_with("operator answers")));
}

#[test]
fn snapshot_age_and_the_stale_flag() {
    let fresh = page_snap(json!({"generated": ago(5), "items": []}), "w", None, None);
    assert_eq!(fresh[0], "== Keeper snapshot 5m old (2026-10-31T07:55Z)");
    let stale = page_snap(json!({"generated": ago(125), "items": []}), "w", None, None);
    assert_eq!(
        stale[0],
        "== Keeper snapshot 2h05m old (2026-10-31T05:55Z) STALE"
    );
    let at = |secs: i64| {
        (now() - Duration::seconds(secs))
            .format("%Y-%m-%dT%H:%M:%SZ")
            .to_string()
    };
    let edge = page_snap(
        json!({"generated": at(30 * 60), "items": []}),
        "w",
        None,
        None,
    );
    assert!(!edge[0].ends_with("STALE"), "{}", edge[0]);
    let past = page_snap(
        json!({"generated": at(30 * 60 + 30), "items": []}),
        "w",
        None,
        None,
    );
    assert_eq!(
        past[0],
        "== Keeper snapshot 30m old (2026-10-31T07:29Z) STALE"
    );
}

#[test]
fn card_claims_lapse_unless_held() {
    for key in ["LAPSE", "plangraph:LAPSE"] {
        for state in ["open", "unknown"] {
            let mut items = vec![item(
                "plangraph:HELD",
                json!({"state": "claimed", "claimed_by": "w"}),
            )];
            if state != "unknown" {
                items.push(item("plangraph:LAPSE", json!({"state": state})));
            }
            let card = format!("- claimed: {key} (claimed, since yesterday), HELD");
            let lapsed: Vec<String> = page(items, "w", None, Some(&card))
                .into_iter()
                .filter(|l| l.starts_with("LAPSED"))
                .collect();
            assert_eq!(
                lapsed,
                [format!("LAPSED {key} state {state}: card says claimed, keeper does not; reclaim or fix the card")]
            );
        }
    }
    for state in ["claimed", "in_review"] {
        let items = vec![item(
            "plangraph:HELD",
            json!({"state": state, "claimed_by": "w"}),
        )];
        let sec = page(
            items,
            "w",
            None,
            Some("- claimed: plangraph:HELD (claimed)"),
        );
        assert!(!sec.iter().any(|l| l.starts_with("LAPSED")));
    }
}

#[test]
fn card_claim_lines_parse_like_the_python_digest() {
    assert_eq!(card_claims("- claimed: X, X\n- claimed: X"), ["X"]);
    for line in [
        "- none",
        "- claimed:",
        "- claimed: (broken, , ???",
        "- claimed: , ???, ()",
    ] {
        assert!(card_claims(line).is_empty(), "{line}");
    }
}
