use super::*;
use serde_json::json;

fn metadata() -> serde_json::Value {
    let package = |name: &str, mark: &[&str]| {
        json!({"name": name, "targets": [{"name": name, "kind": ["bin"]}],
            "metadata": {"plangraph": {"host-binaries": mark}}})
    };
    json!({"packages": [package("pg-a", &["pg-a"]), package("pg-telemetry", &["pg-telemetry"])]})
}

#[test]
fn the_installer_refuses_a_plan_that_leaves_a_marked_binary_out() {
    let (binaries, args) = prepare(&metadata(), false, plan::plan).unwrap();
    assert_eq!(binaries.len(), 2);
    assert!(args.windows(2).any(|w| w == ["--bin", "pg-telemetry"]));
    // A generator that drops the new crate is caught by the marks, not by itself.
    let forgetful: Planner = |metadata, keeper| {
        let mut all = plan::plan(metadata, keeper)?;
        all.retain(|(_, name)| name != "pg-telemetry");
        Ok(all)
    };
    let error = prepare(&metadata(), false, forgetful).unwrap_err();
    assert!(error.contains("pg-telemetry"), "{error}");
}

#[test]
fn the_installer_refuses_a_mark_of_the_wrong_type_before_it_builds() {
    let mut bad = metadata();
    bad["packages"][1]["metadata"]["plangraph"]["host-binaries"] = json!("pg-telemetry");
    let error = prepare(&bad, false, plan::plan).unwrap_err();
    assert!(error.contains("host-binaries must be a list"), "{error}");
}
