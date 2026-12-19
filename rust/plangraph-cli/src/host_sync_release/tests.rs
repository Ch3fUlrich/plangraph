use super::*;
use serde_json::json;

/// Publishing replaces the destination with executable bytes and reports their digest.
#[cfg(unix)]
#[test]
fn publishing_a_release_binary_sets_the_mode_and_returns_the_installed_digest() {
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source");
    let destination = root.path().join("installed");
    fs::write(&source, b"new release").unwrap();
    fs::write(&destination, b"previous release").unwrap();

    let digest = build::publish(&source, &destination, None).unwrap();
    assert_eq!(fs::read(&destination).unwrap(), b"new release");
    assert_eq!(
        fs::metadata(&destination).unwrap().permissions().mode() & 0o777,
        0o755
    );
    assert_eq!(digest, sha256_file(&destination).unwrap());
}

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

#[test]
fn fleet_artifact_receipt_does_not_probe_process_inventory() {
    let result = reader_readback(false, |live| {
        assert!(!live, "fleet receipt must not scan /proc");
        Ok(Some(true))
    })
    .unwrap();
    assert_eq!(result, (None, Some(true)));
    let result = reader_readback(true, |live| Ok(Some(live))).unwrap();
    assert_eq!(result, (Some(true), None));
    let unavailable = |_| Err(io::Error::other("capability readback unavailable"));
    assert_eq!(reader_readback(false, unavailable).unwrap(), (None, None));
    assert!(reader_readback(true, unavailable).is_err());
}
