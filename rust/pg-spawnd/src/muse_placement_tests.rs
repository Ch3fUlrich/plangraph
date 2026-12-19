use super::*;
use serde_json::json;

fn legacy_plan() -> Value {
    let muse = json!({"id":"opencode-go-muse-ember","family":"muse","harness":"opencode"});
    let subq = json!({"id":"opencode-go-subq-savant","family":"subq","harness":"opencode"});
    json!({"first_leg":muse,"legs":[muse,subq],"review_seats":[muse,subq]})
}

#[test]
fn muse_projection_preserves_the_pair_or_reloads_the_legacy_pair() {
    let args =
        json!({"role":"review","writer_families":["gpt"],"card":{"required_review_pair":true}});
    let projected = project_muse_plan(legacy_plan(), args.as_object().unwrap(), true, true, || {
        panic!("legacy route requested for a native Muse pair")
    })
    .map_err(|e| e.into_error_data().message)
    .unwrap();
    let projected: Value = serde_json::from_str(&projected).unwrap();
    assert_eq!(projected["first_leg"]["harness"], "muse");
    assert_eq!(projected["review_seats"][1]["family"], "subq");

    let mut excluded = args;
    excluded["writer_families"] = json!(["meta"]);
    let fallback = project_muse_plan(
        legacy_plan(),
        excluded.as_object().unwrap(),
        true,
        true,
        || Ok(legacy_plan().to_string()),
    )
    .map_err(|e| e.into_error_data().message)
    .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&fallback).unwrap(),
        legacy_plan()
    );
}

#[test]
fn muse_projection_refuses_an_unavailable_pin() {
    let args = json!({"role":"review","leg":crate::muse::leg()["id"],"card":{}});
    let result = project_muse_plan(
        legacy_plan(),
        args.as_object().unwrap(),
        false,
        false,
        || panic!("explicit pin rerouted"),
    );
    assert!(matches!(result, Err(ToolError::Refused{message,..})
        if message == "pinned Muse leg is unavailable"));
}

#[test]
fn muse_all_writers_probe_keeps_legacy_success_on_a_host_without_muse() {
    let args = json!({"all_writers":true});
    let legacy = json!({"ok":true,"probes":[{"id":"fixture","ok":true}]});
    let result = probe_with(args.as_object().unwrap(), None, |argv, _| {
        assert!(argv.contains(&"--all-writers".into()));
        Ok(legacy.to_string())
    })
    .map_err(|e| e.into_error_data().message)
    .unwrap();
    assert_eq!(serde_json::from_str::<Value>(&result).unwrap(), legacy);
}

#[test]
fn muse_explicit_probe_reports_a_missing_client_without_probing_other_legs() {
    let id = &crate::muse::leg()["id"];
    let args = json!({"leg":[id]});
    let result = probe_with(args.as_object().unwrap(), None, |_, _| {
        panic!("legacy probe launched for an explicit Muse-only request")
    })
    .map_err(|e| e.into_error_data().message)
    .unwrap();
    let result: Value = serde_json::from_str(&result).unwrap();
    assert_eq!(result["ok"], false);
    assert_eq!(result["probes"][0]["id"], *id);
    assert_eq!(result["probes"][0]["reason"], "client_missing");
}

#[cfg(unix)]
#[test]
fn muse_probe_merges_the_native_acknowledgement_with_legacy_rows() {
    let dir = tempfile::tempdir().unwrap();
    let executable = dir.path().join("muse");
    pg_worker_core::executable_test_support::write_executable(&executable,
        "#!/bin/sh\nprintf '%s\\n' '{\"payload_type\":\"run.terminal.completed\",\"payload\":{\"terminal\":\"completed\",\"text\":\"MUSE_PROBE_OK\"}}'\n");
    let result = probe_with(&Args::new(), Some(executable), |_, _| {
        Ok(json!({"ok":true,"probes":[{"id":"legacy","ok":true}]}).to_string())
    })
    .map_err(|e| e.into_error_data().message)
    .unwrap();
    let result: Value = serde_json::from_str(&result).unwrap();
    assert_eq!(result["ok"], true);
    assert_eq!(result["probes"][0]["id"], "legacy");
    assert_eq!(result["probes"][1]["id"], crate::muse::leg()["id"]);
    assert_eq!(result["probes"][1]["reason"], "served");
}
