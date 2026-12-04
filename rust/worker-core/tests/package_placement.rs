use pg_worker_core::fleet_series::Sample;
use pg_worker_core::host_readiness::{Record, WRITER_SANDBOX};
use pg_worker_core::package_placement::{choose, Candidate, Policy};

fn host(id: &str, mem: u64, load: f64) -> Candidate {
    Candidate {
        id: id.into(),
        workstation: false,
        ssh: None,
        readiness: Some(Record {
            host: id.into(),
            sandbox: WRITER_SANDBOX.into(),
            checked_at: 100,
            errors: vec![],
            sandbox_status: pg_worker_core::host_readiness::SandboxStatus::from_probe(Ok(())),
        }),
        sample: Some(Sample {
            host: id.into(),
            ts: 100,
            cores: 4,
            reachable: true,
            cpu_load: Some(load),
            mem_avail_mb: Some(mem),
            swap_used_mb: Some(0),
            ..Sample::default()
        }),
    }
}
#[test]
fn selects_admitting_host_and_explains_floor() {
    let result = choose(
        &[
            host("worker", 2000, 0.1),
            host("station", 16000, 1.0),
            host("orchestrator", 8000, 2.0),
        ],
        &Policy::default(),
        100,
    );
    assert_eq!(result.host.as_deref(), Some("station"));
    assert!(result.refusals[0].reason.contains("memory"));
    assert!(result.reason.contains("load/core"));
}

#[test]
fn placement_pressure_report_uses_the_readings_that_drove_the_choice() {
    use pg_worker_core::fleet_series::Rss;
    use pg_worker_core::package_placement::choose_with_pressure;
    use serde_json::{json, to_value};

    let mut pressured = host("pressured", 2048, 1.0);
    let sample = pressured.sample.as_mut().unwrap();
    sample.swap_used_mb = Some(3072);
    sample.psi_mem_avg10 = Some(12.5);
    sample.top_rss = vec![Rss {
        pid: 42,
        name: "fixture compiler".into(),
        rss_mb: 1024,
    }];
    let mut legacy = host("legacy", 12000, 1.0);
    legacy.sample.as_mut().unwrap().swap_used_mb = None;
    let mut mismatched = pressured.clone();
    mismatched.id = "mismatched".into();
    mismatched.readiness.as_mut().unwrap().host = mismatched.id.clone();
    let mut missing = host("missing", 12000, 1.0);
    missing.sample = None;
    let hosts = [pressured, legacy, mismatched, missing];
    let policy = Policy::default();

    let report = choose_with_pressure(&hosts, &policy, 100);
    assert_eq!(report.decision.host.as_deref(), Some("legacy"));
    assert_eq!(
        report.decision.refusals[0].reason,
        "memory below floor after reservation"
    );
    assert_eq!(
        report.decision.refusals[1].reason,
        "sample identity mismatch"
    );
    assert_eq!(report.decision.refusals[2].reason, "missing sample");
    assert_eq!(
        to_value(&report.inputs["pressured"]).unwrap(),
        json!({"sampled_at":100, "mem_available_mb":2048, "swap_used_mb":3072,
               "psi_mem_avg10":12.5,
               "top_rss":[{"pid":42, "name":"fixture compiler", "rss_mb":1024}]})
    );
    assert_eq!(
        to_value(&report.inputs["legacy"]).unwrap(),
        json!({"sampled_at":100, "mem_available_mb":12000, "swap_used_mb":null,
               "psi_mem_avg10":null, "top_rss":[]})
    );
    assert!(report.inputs["mismatched"].is_none());
    assert!(report.inputs["missing"].is_none());

    let mut row = report.log_row("writer");
    assert_eq!(row["class"], "writer");
    assert_eq!(row["now"], 100);
    let inputs = row["decision"]
        .as_object_mut()
        .unwrap()
        .remove("inputs")
        .unwrap();
    assert_eq!(
        row["decision"],
        to_value(choose(&hosts, &policy, 100)).unwrap()
    );
    let (counters, processes) = inputs["pressured"]
        .as_str()
        .unwrap()
        .split_once(" top_rss=")
        .unwrap();
    assert_eq!(
        counters,
        "sampled_at=100 mem_available_mb=2048 swap_used_mb=3072 psi_mem_avg10=12.5"
    );
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(processes).unwrap(),
        json!([{"pid":42,"name":"fixture compiler","rss_mb":1024}])
    );
    assert_eq!(
        inputs["legacy"],
        "sampled_at=100 mem_available_mb=12000 swap_used_mb=? psi_mem_avg10=? top_rss=[]"
    );
    assert_eq!(inputs["mismatched"], "top_rss=null");
    assert_eq!(inputs["missing"], "top_rss=null");
}
#[test]
fn all_busy_queues_and_unreachable_is_refused() {
    let mut hosts = vec![
        host("worker", 8000, 5.0),
        host("station", 8000, 5.0),
        host("orchestrator", 8000, 1.0),
    ];
    hosts[2].sample.as_mut().unwrap().reachable = false;
    let result = choose(&hosts, &Policy::default(), 100);
    assert!(result.host.is_none());
    assert_eq!(result.refusals.len(), 3);
    assert_eq!(result.refusals[2].reason, "unreachable");
}
#[test]
fn stale_future_unknown_and_workstation_permission_fail_closed() {
    let mut row = host("station", 16000, 0.0);
    row.workstation = true;
    assert!(choose(&[row.clone()], &Policy::default(), 100)
        .host
        .is_none());
    let policy = Policy {
        allow_workstation: true,
        ..Policy::default()
    };
    assert!(choose(&[row.clone()], &policy, 100).host.is_some());
    row.readiness.as_mut().unwrap().checked_at = 300;
    for (stamp, reason) in [(0, "stale sample"), (301, "future sample")] {
        row.sample.as_mut().unwrap().ts = stamp;
        let result = choose(&[row.clone()], &policy, 300);
        assert_eq!(result.refusals[0].reason, reason);
    }
    row.sample.as_mut().unwrap().ts = 300;
    row.sample.as_mut().unwrap().cpu_load = None;
    assert!(choose(&[row], &policy, 300).host.is_none());
}

#[test]
fn refresh_probes_only_stale_samples_and_records_unreachable() {
    let mut rows = vec![host("fresh", 9000, 0.0), host("stale", 9000, 0.0)];
    rows[1].sample.as_mut().unwrap().ts = 0;
    let mut called = Vec::new();
    pg_worker_core::package_placement::refresh_with(&mut rows, 200, |h| {
        called.push(h.id.clone());
        Err(std::io::Error::other("offline"))
    });
    assert_eq!(called, ["stale"]);
    assert_eq!(
        choose(&rows, &Policy::default(), 200).host.as_deref(),
        Some("fresh")
    );
    assert!(!rows[1].sample.as_ref().unwrap().reachable);
}

#[test]
fn stricter_host_limits_and_readiness_exclusions_are_binding() {
    let mut policy = Policy::default();
    policy.host_limits.insert("worker".into(), (4096, 2048));
    assert!(choose(&[host("worker", 6000, 0.0)], &policy, 100)
        .host
        .is_none());
    policy.excluded_hosts.insert("station".into());
    let result = choose(
        &[host("station", 16000, 0.0), host("worker", 16000, 1.0)],
        &policy,
        100,
    );
    assert_eq!(result.host.as_deref(), Some("worker"));
    assert_eq!(
        result.refusals[0].reason,
        "host excluded by readiness preflight"
    );
}

#[test]
fn registry_ranks_by_memory_above_floor_and_keeps_fallback_last() {
    use pg_worker_core::hosts::{HostRegistry, Role};
    let mut value: serde_json::Value = serde_json::from_str(include_str!(
        "../../../docs/schemas/examples/hosts.example.json"
    ))
    .unwrap();
    let template = value["hosts"][0].clone();
    value["self"] = "primary-a".into();
    value["public_repos"] = serde_json::json!(["plangraph"]);
    value["hosts"] = ["primary-a", "primary-b", "fallback"]
        .into_iter()
        .map(|id| {
            let mut host = template.clone();
            host["id"] = id.into();
            host["aliases"] = serde_json::json!([]);
            host["placement_fallback"] = (id == "fallback").into();
            host["caps"]["mem_floor_mb"] = if id == "primary-a" { 12000 } else { 4000 }.into();
            host
        })
        .collect();
    let registry = HostRegistry::from_json_str(&value.to_string()).unwrap();
    let mut policy = Policy::default();
    policy.apply_registry(&registry, Role::Implement);
    let result = choose(
        &[
            host("fallback", 64000, 0.0),
            host("primary-a", 22000, 0.1),
            host("primary-b", 18000, 1.0),
        ],
        &policy,
        100,
    );
    assert_eq!(result.host.as_deref(), Some("primary-b"));
    assert!(result.reason.contains("14000 MB above floor"));
}
#[test]
fn ssh_host_without_ssh_target_routes_by_its_id() {
    let registry = pg_worker_core::hosts::HostRegistry::from_json_str(include_str!(
        "../../../docs/schemas/examples/hosts.example.json"
    ))
    .unwrap();
    let state = tempfile::tempdir().unwrap();
    let hosts = pg_worker_core::package_placement::load(&registry, state.path(), 100);
    let route = |id: &str| hosts.iter().find(|h| h.id == id).unwrap().ssh.clone();
    assert_eq!(route("compact").as_deref(), Some("compact"));
    assert_eq!(
        route("workstation").as_deref(),
        Some("worker.example.invalid")
    );
}

#[test]
fn fleet_placement_replays_preference_and_refusals() {
    use pg_worker_core::hosts::Role;

    let mut primary = host("primary", 12000, 1.0);
    let mut station = host("station", 24000, 1.0);
    station.workstation = true;
    let fallback = host("fallback", 40000, 1.0);
    for role in [Role::Implement, Role::Review] {
        let mut policy = Policy::default().with_fleet_placement(
            role,
            "primary",
            ["fallback".into()].into(),
            &[Role::Orchestrate],
            [
                ("primary".into(), (6000, 5000)),
                ("station".into(), (6000, 5000)),
            ]
            .into(),
        );
        let result = choose(
            &[station.clone(), fallback.clone(), primary.clone()],
            &policy,
            100,
        );
        assert_eq!(result.host.as_deref(), Some("primary"));
        assert_eq!(
            result.refusals[0].reason,
            "role not permitted on fallback host"
        );

        policy.disk_space.insert("primary".into(), (4999, 5000));
        let result = choose(&[station.clone(), primary.clone()], &policy, 100);
        assert_eq!(result.host.as_deref(), Some("station"));
        assert_eq!(result.refusals[0].reason, "disk below floor");

        policy.disk_space.insert("primary".into(), (5000, 5000));
        primary.sample.as_mut().unwrap().mem_avail_mb = Some(5047);
        let result = choose(&[station.clone(), primary.clone()], &policy, 100);
        assert_eq!(result.host.as_deref(), Some("station"));
        assert_eq!(
            result.refusals[0].reason,
            "memory below floor after reservation"
        );
        primary.sample.as_mut().unwrap().mem_avail_mb = Some(12000);
    }

    let policy = Policy::default().with_fleet_placement(
        Role::Orchestrate,
        "primary",
        ["fallback".into()].into(),
        &[Role::Orchestrate],
        [
            ("fallback".into(), (5000, 5000)),
            ("station".into(), (5000, 5000)),
        ]
        .into(),
    );
    let result = choose(&[fallback.clone(), station.clone(), primary], &policy, 100);
    assert_eq!(result.host.as_deref(), Some("station"));
    assert_eq!(result.refusals[0].reason, "unknown disk capacity");

    station.sample.as_mut().unwrap().cpu_load = Some(4.0);
    let result = choose(&[station, fallback], &policy, 100);
    assert_eq!(result.host.as_deref(), Some("fallback"));
    assert_eq!(result.refusals[0].reason, "load gate");
}
