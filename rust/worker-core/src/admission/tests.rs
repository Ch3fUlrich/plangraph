use super::*;
use crate::{host_probe::HostProbe, hosts::HostClass};
use serde_json::{json, Value};

fn reading(host: &str, total_gib: u64, free_gib: u64, cpus: usize, load: f64) -> Value {
    json!({
        "host":host, "ts":1000, "reachable":true, "placement_open":true,
        "mem_total_mb":total_gib * 1024, "mem_available_mb":free_gib * 1024, "mem_floor_mb":2048,
        "cpus":cpus, "load1":load, "load5":load,
        "swap_used_mb":8192, "swap_in_pages_per_s":0.0, "psi_mem_avg10":0.0, "psi_cpu_avg10":0.0,
        "work_free_bytes":80000000000_u64, "cargo_free_bytes":80000000000_u64,
        "capabilities":{
            "checked_at":1000, "sandbox_ok":true, "tools_ok":true, "tokens_ok":true,
            "trust_ok":true, "cargo_tools_ok":true, "keeper_ok":true,
            "run_root_ok":true, "target_dir_ok":true
        }
    })
}

#[test]
fn recorded_headroom_replay() {
    let mut ctl = reading("ctl", 16, 4, 6, 3.0);
    ctl["controller"] = json!(true);
    let build = reading("build", 30, 20, 12, 2.0);
    let work = reading("work", 64, 60, 32, 4.0);
    let mut request: Request = serde_json::from_value(json!({
        "now":1000, "class":"reviewer", "demand":{"mem_mb":1024,"cores":1.0},
        "hosts":[ctl, build, work]
    }))
    .unwrap();
    assert_eq!(decide(&request).unwrap().host.as_deref(), Some("work"));
    request.hosts[2].load1 = Some(23.8);
    assert_eq!(decide(&request).unwrap().host.as_deref(), Some("work"));
    request.class = RunClass::CargoTest;
    request.demand = Demand {
        mem_mb: 8192,
        cores: 4.0,
    };
    assert_eq!(decide(&request).unwrap().host.as_deref(), Some("build"));
    request.hosts[1].cargo_slots_free = Some(0);
    assert!(decide(&request).unwrap().host.is_none());
    request.class = RunClass::Reviewer;
    request.demand = Demand {
        mem_mb: 1024,
        cores: 1.0,
    };
    request.hosts[2].cargo_slots_free = Some(0);
    assert_eq!(decide(&request).unwrap().host.as_deref(), Some("work"));
    request.hosts[2].swap_in_pages_per_s = Some(201.0);
    assert_eq!(decide(&request).unwrap().host.as_deref(), Some("build"));
    request.now = 1121;
    request.hosts[0].ts = 1121;
    request.hosts[0].capabilities.as_mut().unwrap().checked_at = 1121;
    assert!(decide(&request).unwrap().host.is_none());
    request.class = RunClass::SessionAttended;
    assert_eq!(decide(&request).unwrap().host.as_deref(), Some("ctl"));
}

#[test]
fn cache_uses_two_readings_for_swap_rate_and_rejects_unknown() {
    let probe = |ts_ms, swap_in_pages| -> HostProbe {
        serde_json::from_value(json!({
            "host_id":"build","os":"fixture","mem_total_mb":8000,"mem_available_mb":6000,
            "swap_total_mb":4000,"swap_free_mb":0,"cpus":6,"load1":1.0,
            "ts_ms":ts_ms,"swap_in_pages":swap_in_pages
        }))
        .unwrap()
    };
    let mut cache = source::ProbeCache::default();
    assert_eq!(
        cache
            .read("build", 100_000, || Some(probe(100_000, 100)))
            .unwrap()
            .swap_in_pages_per_s,
        None
    );
    assert!(cache
        .read("build", 129_000, || panic!("cache miss"))
        .is_some());
    assert_eq!(
        cache
            .read("build", 130_000, || Some(probe(130_000, 160)))
            .unwrap()
            .swap_in_pages_per_s,
        Some(2.0)
    );
    assert!(cache.read("build", 160_000, || None).is_none());
    assert!(cache
        .read("build", 251_000, || Some(probe(130_000, 160)))
        .is_none());
}

#[cfg(target_os = "linux")]
#[test]
fn probe_reads_pressure_and_swap_from_fixture_proc_root() {
    let proc = tempfile::tempdir().unwrap();
    let root = proc.path();
    std::fs::create_dir(root.join("pressure")).unwrap();
    std::fs::write(
        root.join("meminfo"),
        "MemTotal: 8192000 kB\nMemAvailable: 4096000 kB\nSwapTotal: 1024 kB\nSwapFree: 0 kB\n",
    )
    .unwrap();
    std::fs::write(root.join("loadavg"), "0.80 0.86 0.90 1/10 2").unwrap();
    std::fs::write(
        root.join("pressure/cpu"),
        "some avg10=21.00 avg60=9.00 avg300=1.01 total=5",
    )
    .unwrap();
    std::fs::write(
        root.join("pressure/memory"),
        "some avg10=3.25 avg60=2.00 avg300=1.00 total=5",
    )
    .unwrap();
    std::fs::write(root.join("vmstat"), "pswpout 99\npswpin 71\n").unwrap();
    let observed = crate::host_probe::probe_load_optional_at("build", root, 8, 5000).unwrap();
    assert_eq!(observed.psi_cpu_avg10, Some(21.0));
    assert_eq!(observed.psi_mem_avg10, Some(3.25));
    assert_eq!(observed.swap_in_pages, Some(71));
    std::fs::write(root.join("vmstat"), "pswpin invalid\n").unwrap();
    assert_eq!(
        crate::host_probe::probe_load_optional_at("build", root, 8, 5000)
            .unwrap()
            .swap_in_pages,
        None,
    );
}

#[test]
fn learn_prefers_sampled_p90_with_minimum_and_clamps() {
    let seed = Demand {
        mem_mb: 1024,
        cores: 2.0,
    };
    let class = RunClass::Writer;
    let host = HostClass::Worker;
    let runs: Vec<_> = (1..=10)
        .map(|ended_at| learn::CompletedRun {
            class,
            host_class: host,
            ended_at,
            peak_rss_mb: ended_at * 512,
            cpu_seconds: 1.0,
            wall_s: 10.0,
        })
        .collect();
    assert_eq!(
        learn::demand(seed, &runs[..9], class, host, 10).mem_mb,
        1024
    );
    let learned = learn::demand(seed, &runs, class, host, 10);
    assert_eq!(learned.mem_mb, 2048);
    assert_eq!(learned.cores, 1.0);
}

#[test]
fn cpu_watermarks_hold_over_flapping_samples() {
    let marks = Watermarks::default();
    let mut closed = false;
    for (load, expected) in [
        (0.91, false),
        (0.93, true),
        (0.91, true),
        (0.85, true),
        (0.84, false),
    ] {
        closed = marks.closed(closed, load);
        assert_eq!(closed, expected, "load {load}");
    }
}

#[test]
fn committed_reservations_reduce_capacity_until_expiry() {
    let state = tempfile::tempdir().unwrap();
    let host = reading("build", 30, 20, 12, 2.0);
    let request = |now| {
        let mut host = host.clone();
        host["ts"] = json!(now);
        host["capabilities"]["checked_at"] = json!(now);
        serde_json::from_value(json!({
            "now":now, "class":"writer", "demand":{"mem_mb":10240,"cores":1.0}, "hosts":[host]
        }))
        .unwrap()
    };
    let first = ledger::reserve(state.path(), "run-first", request(1000)).unwrap();
    assert_eq!(first.host.as_deref(), Some("build"));
    let blocked = ledger::reserve(state.path(), "run-second", request(1001)).unwrap();
    assert!(blocked.host.is_none());
    let next = ledger::reserve(state.path(), "run-second", request(1120)).unwrap();
    assert_eq!(next.host.as_deref(), Some("build"));
}
