use plangraph_cli::deploy_manifest::{
    fleet_view::{fleet_view, Candidate, LEDGER_MAX_AGE_SECONDS},
    guard::check,
    ledger::{Ledger, Pins},
};
use serde_json::json;

#[test]
fn guard_fixture_uses_the_shared_classified_view() {
    let mut registry = pg_worker_core::hosts::HostRegistry::from_json_str(include_str!(
        "../../../docs/schemas/examples/hosts.example.json"
    ))
    .unwrap();
    registry.hosts.truncate(1);
    let pins = Pins {
        manifest_sha256: "a".repeat(64),
        release_stamp: "b".repeat(64),
    };
    let now = 1_798_496_000;
    let ledger: Ledger = serde_json::from_value(json!({
        "schema":1, "host":"code", "written_at":now, "pins":pins,
        "rows":[{"key":"unit:sample","state":"live","reason":""}]
    }))
    .unwrap();
    let candidates = [Candidate {
        name: "code.json",
        ledger: &ledger,
    }];
    let view = fleet_view(&registry, "plangraph", &pins, now, &candidates).unwrap();
    assert!(check(Some(&view), &[], now).is_empty());

    let later = now + LEDGER_MAX_AGE_SECONDS + 1;
    let view = fleet_view(&registry, "plangraph", &pins, later, &candidates).unwrap();
    let findings = check(Some(&view), &[], later);
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].code, "deploy_ledger_stale");
    assert!(findings[0].detail.contains("code"));
}
