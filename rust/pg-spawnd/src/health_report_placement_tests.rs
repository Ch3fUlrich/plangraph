use super::*;
use std::fs;

#[test]
fn placement_report_joins_refused_hosts_to_their_recorded_pressure() {
    let state = tempfile::tempdir().unwrap();
    let path = state.path().join("decisions.jsonl");
    let reason = "swap-in 201.00 pages/s, memory pressure 3.25";
    let top_rss = json!([
        {"pid":42,"name":"fixture compiler","rss_mb":4096},
        {"pid":43,"name":"fixture-test","rss_mb":2048}
    ]);
    let legacy = "mem_available_mb=4096 load_per_core=? work_free_gb=? cargo_free_gb=?";
    let pressure = format!(
        "mem_available_mb=16384 load_per_core=0.06 work_free_gb=200 cargo_free_gb=200 \
         mem_total_mb=65536 swap_total_mb=8192 swap_used_mb=6144 swap_in_pages_per_s=201 \
         psi_mem_avg10=3.25 top_rss={top_rss}"
    );
    let refusal = json!({"now":3600,"class":"writer","decision":{
        "host":null,"reason":"queue: no host admits",
        "refusals":[{"host":"worker","reason":reason}],
        "inputs":{"other":legacy,"worker":pressure}
    }});
    let old_refusal = json!({"now":3700,"class":"writer","decision":{
        "host":null,"refusals":[{"host":"old","reason":"placement closed"}],
        "inputs":{"old":legacy,"worker":pressure}
    }});
    let admitted = json!({"now":3800,"class":"writer","decision":{
        "host":"worker","refusals":[],"inputs":{"worker":pressure}
    }});
    let mut outside = refusal.clone();
    outside["now"] = json!(7200);
    fs::write(
        &path,
        format!("{refusal}\n{old_refusal}\n{admitted}\n{outside}\n"),
    )
    .unwrap();

    let result = read_refusals(&path, 3600, 7200).unwrap();
    assert_eq!(
        json!(result),
        json!([
            {"now":3600,"class":"writer","host":"worker","reason":reason,
             "mem_total_mb":65536,"mem_available_mb":16384,"mem_available_pct":25.0,
             "swap_total_mb":8192,"swap_used_mb":6144,"swap_used_pct":75.0,
             "swap_in_pages_per_s":201.0,"psi_mem_avg10":3.25,"top_rss":top_rss,
             "command_plan":null},
            {"now":3700,"class":"writer","host":"old","reason":"placement closed",
             "mem_total_mb":null,"mem_available_mb":4096,"mem_available_pct":null,
             "swap_total_mb":null,"swap_used_mb":null,"swap_used_pct":null,
             "swap_in_pages_per_s":null,"psi_mem_avg10":null,"top_rss":null,
             "command_plan":null}
        ])
    );
}

#[test]
fn missing_decision_log_has_no_refusals() {
    let state = tempfile::tempdir().unwrap();
    let path = state.path().join("decisions.jsonl");
    assert!(read_refusals(&path, 3600, 7200).unwrap().is_empty());
}

#[test]
fn reports_native_writers_over_the_host_limit() {
    let records = vec![
        json!({"run_id":"run-one","run_kind":"native-codex","host":"worker","status":"waiting","writer_places":1}),
        json!({"run_id":"run-two","run_kind":"native-codex","host":"worker","status":"running","writer_places":1}),
        json!({"run_id":"run-three","run_kind":"native-codex","host":"worker","status":"queued","writer_places":1}),
    ];
    let (_, alerts) = report(&records, &BTreeMap::new(), 0, 3600);
    assert_eq!(
        alerts,
        ["RED native writer places exceeded: host=worker active=2 places=1"]
    );
}
