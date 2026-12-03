//! Two fixed-facts feeders sharing one fake claim registry.
#[cfg(target_os = "linux")]
mod feeder_safety_support;
mod feeder_support;

use feeder_support::{assert_disjoint, facts, item, ready, Host, Registry};
use plangraph_cli::feeder::{tick, with_spec_write_sets, HostFacts, Policy, Run};
use serde_json::{json, Value};
use std::sync::Arc;
use std::{fs, path::Path};

const HOSTS: [&str; 2] = ["worker-a", "worker-b"];

fn policy(batch_max_items: usize) -> Policy {
    Policy {
        max_writers: HOSTS.into_iter().map(|host| (host.into(), 5)).collect(),
        ..feeder_support::policy(batch_max_items)
    }
}

fn simulate(
    ready: &Value,
    runs: &[Run],
    sample: &HostFacts,
    policy: &Policy,
    dry: bool,
    host: &mut Host,
) -> Value {
    tick(
        ready, runs, sample, policy, "rules", "/repo", "/reviews", dry, host,
    )
}

fn assert_refusal(row: &Value, reason: &str) {
    assert_eq!(row["decision"], "refused", "{row}");
    assert_eq!(row["reason"], reason, "{row}");
    assert_eq!(row["refusals"], json!([reason]), "{row}");
}

fn assert_no_effects(registry: &Registry) {
    assert!(registry.epochs.is_empty() && registry.claimed.is_empty());
    assert!(registry.started.is_empty());
    assert!(registry.releases.is_empty());
    assert!(registry.status_paths.is_empty());
}

#[test]
fn stock_feeder_loader_reads_the_committed_write_set() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let key = "FEEDER-LIVE-ALL-HOSTS";
    let card = fs::read_to_string(repo.join(format!("docs/specs/{key}.card.yaml"))).unwrap();
    let card: Value = serde_json::from_str(&card).unwrap();
    let write_set: Vec<String> = serde_json::from_value(card["cards"][key]["write_set"].clone())
        .expect("committed JSON card has an ordered write set");
    assert!(!write_set.is_empty());
    let expected = json!({"key": format!("plangraph:{key}"), "state": "open", "files": write_set});
    let mut candidate = expected.clone();
    candidate["files"] = json!(["src/incoming.rs"]);
    assert_ne!(candidate["files"], expected["files"]);
    let (admitted, skipped) = with_spec_write_sets(&ready(vec![candidate]), &repo);
    assert!(skipped.is_empty(), "{skipped:?}");
    assert_eq!(admitted, ready(vec![expected]));
}

#[test]
fn two_hosts_adjust_slots_independently() {
    let items = [
        item("ALPHA-1", 9, &["src/a.rs"]),
        item("ALPHA-2", 8, &["src/a.rs"]),
        item("BETA-1", 7, &["src/b.rs"]),
        item("GAMMA-1", 6, &["src/c.rs"]),
        item("DELTA-1", 5, &["src/d.rs"]),
    ];
    let doc = ready(items.to_vec());
    let p = policy(2);
    let registry = Arc::default();
    let [mut left, mut right] = HOSTS.map(|_| Host::new(&registry, &items));
    let [mut left_facts, mut right_facts] = HOSTS.map(facts);
    let high_ram = 2 * p.ram_per_run_bytes;
    let low_ram = p.ram_per_run_bytes - 1;
    (left_facts.free_ram_bytes, right_facts.free_ram_bytes) = (high_ram, low_ram);

    let first = simulate(&doc, &[], &left_facts, &p, false, &mut left);
    assert_eq!(first["slots"], 2, "{first}");
    assert_eq!(first["stopped"], "ram", "{first}");
    let runs = {
        let state = registry.lock().unwrap();
        let [alpha, beta] = state.started.as_slice() else {
            panic!("expected two initial starts: {:?}", state.started);
        };
        assert_eq!(alpha, &["plangraph:ALPHA-1", "plangraph:ALPHA-2"]);
        assert_eq!(beta, &["plangraph:BETA-1"]);
        assert_eq!(state.claimed["plangraph:ALPHA-2"], ["src/a.rs"]);
        [alpha, beta].map(|keys| Run {
            item_key: keys[0].clone(),
            item_keys: keys.clone(),
            host: left_facts.host.clone(),
            status: "running".into(),
            role: "implement".into(),
            files: state.claimed[&keys[0]].clone(),
            ..Run::default()
        })
    };
    assert_eq!(runs[0].files, ["src/a.rs"]);
    assert_eq!(runs[1].files, ["src/b.rs"]);
    let blocked = simulate(&doc, &runs, &right_facts, &p, false, &mut right);
    assert_refusal(&blocked, "ram");
    assert_eq!(blocked["item_key"], "plangraph:GAMMA-1");
    assert_eq!(registry.lock().unwrap().epochs.len(), 3);

    for sample in [&mut left_facts, &mut right_facts] {
        sample.now += 60;
        sample.observed_at += 60;
    }
    left_facts.running_writers = runs.len();
    (left_facts.free_ram_bytes, right_facts.free_ram_bytes) = (low_ram, high_ram);
    let blocked = simulate(&doc, &runs, &left_facts, &p, false, &mut left);
    assert_refusal(&blocked, "ram");
    assert_eq!(blocked["item_key"], "plangraph:GAMMA-1");
    assert_eq!(registry.lock().unwrap().epochs.len(), 3);

    let second = simulate(&doc, &runs, &right_facts, &p, false, &mut right);
    assert_eq!(second["decision"], "spawned", "{second}");
    assert_eq!(second["slots"], 2, "{second}");
    let state = registry.lock().unwrap();
    assert_eq!(state.started[2], ["plangraph:GAMMA-1"]);
    assert_eq!(state.started[3], ["plangraph:DELTA-1"]);
    assert_eq!(state.claimed["plangraph:GAMMA-1"], ["src/c.rs"]);
    assert_eq!(state.claimed["plangraph:DELTA-1"], ["src/d.rs"]);
    drop(state);

    let blocked_doc = ready(vec![items[0].clone()]);
    let peer_doc = ready(vec![items[2].clone()]);
    for (blocked, peer) in [(HOSTS[0], HOSTS[1]), (HOSTS[1], HOSTS[0])] {
        let mut disk = facts(blocked);
        let mut quota = disk.clone();
        disk.free_disk_bytes = p.disk_floor_bytes - 1;
        quota.quota_remaining_percent = Some(p.quota_floor_percent);
        for (reason, bad) in [("disk", disk), ("provider_quota", quota)] {
            let registry = Arc::default();
            let mut host = Host::new(&registry, &items);
            let row = simulate(&blocked_doc, &[], &bad, &p, false, &mut host);
            assert_refusal(&row, reason);
            assert_no_effects(&registry.lock().unwrap());
            let mut host = Host::new(&registry, &items);
            let row = simulate(&peer_doc, &[], &facts(peer), &p, false, &mut host);
            assert_eq!(row["decision"], "spawned", "{peer}: {row}");
            let state = registry.lock().unwrap();
            assert_eq!(state.started, [["plangraph:BETA-1"]]);
            assert_eq!(state.claimed["plangraph:BETA-1"], ["src/b.rs"]);
        }
    }
}

#[test]
fn two_hosts_keep_disjoint_scope_with_stale_ready_views() {
    let items = [
        item("ALPHA-1", 9, &["src/a.rs"]),
        item("BETA-1", 8, &["src/a.rs"]),
        item("GAMMA-1", 7, &["src/c.rs"]),
    ];
    let p = policy(1);
    let first_ready = ready(vec![items[0].clone()]);
    for order in [HOSTS, [HOSTS[1], HOSTS[0]]] {
        let registry = Arc::default();
        let [mut first, mut second] = order.map(|_| Host::new(&registry, &items));
        let [a, b] = order.map(|host| HostFacts {
            free_ram_bytes: p.ram_per_run_bytes,
            ..facts(host)
        });
        let stale_ready = ready(items[1..].to_vec());
        let stale_runs: [Run; 0] = [];
        first.queued = true;
        let queued = simulate(&first_ready, &stale_runs, &a, &p, false, &mut first);
        assert_eq!(queued["decision"], "pending", "{queued}");
        assert_eq!(queued["run"]["status"], "queued");
        let winner = simulate(&stale_ready, &stale_runs, &b, &p, false, &mut second);
        assert_eq!(winner["decision"], "spawned", "{winner}");
        assert_eq!(winner["item_key"], "plangraph:GAMMA-1");
        let beta = "plangraph:BETA-1";
        let skip = json!({"item_key": beta, "reason": "files_reserved_by:plangraph:ALPHA-1"});
        assert_eq!(winner["skipped"], json!([skip]));
        let state = registry.lock().unwrap();
        let beta_check = (beta.to_owned(), vec![beta.to_owned()]);
        assert!(state.rival_batches.contains(&beta_check));
        assert_eq!(state.releases, [(beta.to_owned(), state.epochs[beta])]);
        assert_eq!(
            state.started,
            [["plangraph:ALPHA-1"], ["plangraph:GAMMA-1"]]
        );
        assert_eq!(state.claimed.len(), 2);
        assert_eq!(state.claimed["plangraph:ALPHA-1"], ["src/a.rs"]);
        assert_eq!(state.claimed["plangraph:GAMMA-1"], ["src/c.rs"]);
        assert_disjoint(&state);
    }
}

#[test]
fn two_hosts_keep_the_hold_and_dry_run_side_effect_free() {
    let p = policy(1);
    let registry = Arc::default();
    let items = [
        item("ALPHA-1", 9, &["src/a.rs"]),
        item("BETA-1", 8, &["src/b.rs"]),
    ];
    for dry in [false, true] {
        for (host, candidate) in HOSTS.into_iter().zip(&items) {
            let mut sample = facts(host);
            sample.kill_switch = !dry;
            let mut adapter = Host::new(&registry, &items);
            let doc = ready(vec![candidate.clone()]);
            let row = simulate(&doc, &[], &sample, &p, dry, &mut adapter);
            if dry {
                let batches = row["would_start"].as_array().expect("preview batches");
                assert_eq!(batches.len(), 1, "{row}");
                let batch = &batches[0];
                assert_eq!(batch["decision"], "would_spawn");
                assert_eq!(batch["item_key"], candidate["key"]);
                let key = candidate["key"].as_str().unwrap();
                assert_eq!(batch["card"]["files"], json!(adapter.files[key]));
            } else {
                assert_refusal(&row, "kill_switch");
            }
            assert_no_effects(&registry.lock().unwrap());
        }
    }
}

#[test]
fn two_hosts_release_only_the_refused_batch_and_keep_uncertain_claims() {
    let own = ["plangraph:ALPHA-1", "plangraph:ALPHA-2"];
    let peer = "plangraph:BETA-1";
    let items = [
        item("ALPHA-1", 9, &["src/a.rs"]),
        item("ALPHA-2", 8, &["src/b.rs"]),
        item("BETA-1", 7, &["src/c.rs"]),
    ];
    let p = policy(2);
    let own_ready = ready(items[..2].to_vec());
    let peer_ready = ready(vec![items[2].clone()]);
    for uncertain in [false, true] {
        let registry = Arc::default();
        let [mut left, mut right] = HOSTS.map(|_| Host::new(&registry, &items));
        right.queued = true;
        let queued = simulate(&peer_ready, &[], &facts(HOSTS[1]), &p, false, &mut right);
        assert_eq!(queued["decision"], "pending", "{queued}");
        let peer_epoch = registry.lock().unwrap().epochs[peer];

        left.fail_start = !uncertain;
        left.start_uncertain = uncertain;
        let failed = simulate(&own_ready, &[], &facts(HOSTS[0]), &p, false, &mut left);
        assert_eq!(failed["decision"], "refused", "{failed}");
        assert_eq!(failed["item_key"], own[0], "{failed}");
        assert_eq!(failed["error"], true, "{failed}");

        let state = registry.lock().unwrap();
        assert_eq!(state.epochs.len(), 3);
        assert_eq!(state.epochs[peer], peer_epoch);
        assert_eq!(state.claimed[peer], ["src/c.rs"]);
        assert_eq!(state.started, [[peer]]);
        if uncertain {
            assert_eq!(
                failed["reason"],
                "spawn outcome uncertain; claims retained: admission reply missing"
            );
            assert!(state.releases.is_empty());
            assert!(own.into_iter().all(|key| state.claimed.contains_key(key)));
        } else {
            assert_eq!(
                failed["reason"],
                "spawn failed; claim released: spawner denied"
            );
            assert_eq!(
                state.releases,
                own.map(|key| (key.to_owned(), state.epochs[key]))
            );
            assert_eq!(state.claimed.len(), 1);
        }
        assert_disjoint(&state);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn held_host_preserves_terminal_receipt_while_peer_settles() {
    use feeder_safety_support::{Feeder, FIXED_FACTS, JOURNAL, MARKER, RECEIPT};

    let [held, peer] = HOSTS.map(Feeder::new);
    let old_receipt = held.seed_terminal_no_commit();
    peer.seed_terminal_no_commit();
    held.write(MARKER, "");
    peer.write("ready.json", r#"{"items":[]}"#);

    let (exit, held_row) = held.feed("", FIXED_FACTS);
    assert_eq!(exit, 0, "{held_row}");
    assert_refusal(&held_row, "kill_switch");

    let (exit, peer_row) = peer.feed("", FIXED_FACTS);
    assert_eq!(exit, 0, "{peer_row}");
    assert_eq!(peer_row["decision"], "idle", "{peer_row}");
    assert_eq!(peer.rows(JOURNAL), [peer_row]);
    assert_eq!(
        peer.rows("releases"),
        [json!({"key":"plangraph:OLD-1","epoch":41})]
    );
    assert!(!peer.at(RECEIPT).exists());
    assert!(!peer.at("held-41").exists());
    assert!(!peer.at("spawns").exists());

    let preview_args = [FIXED_FACTS, &["--readback"]].concat();
    let (exit, preview) = held.feed("", &preview_args);
    assert_eq!(exit, 0, "{preview}");
    assert_eq!(preview["decision"], "would_spawn");
    assert_eq!(preview["kill_switch_ignored"], true);
    assert_eq!(held.rows(JOURNAL), [held_row]);
    assert_eq!(fs::read_to_string(held.at(RECEIPT)).unwrap(), old_receipt);
    assert_eq!(fs::read_to_string(held.at("held-41")).unwrap(), "41\n");
    for file in ["claims", "releases", "spawns"] {
        assert!(
            !held.at(file).exists(),
            "unexpected held-host effect: {file}"
        );
    }
}
