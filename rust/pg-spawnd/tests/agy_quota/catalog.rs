//! Review-priority contracts exposed by the Rust catalog renderer.

use serde_json::Value;
use std::{collections::BTreeSet, process::Command};

/// Read the native review catalog through the shipped Rust command.
fn review_order(args: &[&str]) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_pg-spawnd"))
        .arg("render-review-order")
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

/// A catalog review candidate is probed once, at its route rank.
#[test]
fn review_probes_share_catalog_route_rank_and_visit_each_leg_once() {
    let order = review_order(&["--probe", "gpt-6.2-sol-medium"]);
    let ids = order["ids"].as_array().unwrap();
    let distinct = ids
        .iter()
        .map(|id| id.as_str().unwrap())
        .collect::<BTreeSet<_>>();
    assert_eq!(distinct.len(), ids.len(), "{ids:?}");
    let index = |leg| ids.iter().position(|id| id == leg).unwrap();
    assert!(
        index("opencode-go-kimi-k3.1-pro") < index("agy-gemini-4-argon-low"),
        "{ids:?}"
    );
    for (rank, id) in ids.iter().enumerate() {
        assert_eq!(order["ranks"][id.as_str().unwrap()], rank);
    }
}

/// D-7215 carries catalog priority for ordinary native reviews and preserves D-7192 seats.
#[test]
fn native_review_prefers_hydrogen_then_muse_then_subq() {
    let temp = tempfile::tempdir().unwrap();
    let missing = temp.path().join("review-order.json");
    let projection = review_order(&["--load", missing.to_str().unwrap(), "gpt-6.2-sol-medium"]);
    assert_eq!(
        projection["native"]["ids"].as_array().unwrap()[..5],
        [
            "agy-gemini-4-hydrogen-high",
            "opencode-go-muse-ember",
            "opencode-meta-muse-ember",
            "opencode-go-subq-savant",
            "opencode-go-deepseek-v4-flash",
        ]
    );
    assert_eq!(
        projection["required"]["ids"].as_array().unwrap()[..5],
        [
            "opencode-go-muse-ember",
            "opencode-meta-muse-ember",
            "opencode-go-subq-savant",
            "opencode-go-deepseek-v4-flash",
            "agy-gemini-4-hydrogen-high",
        ]
    );
    for kind in ["native", "required"] {
        let order = &projection[kind];
        for (rank, id) in order["ids"].as_array().unwrap().iter().take(5).enumerate() {
            assert_eq!(order["ranks"][id.as_str().unwrap()], rank, "{kind}: {id}");
        }
    }
}
