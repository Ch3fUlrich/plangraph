#[path = "../../test_support/python.rs"]
mod test_python;

use serde_json::{json, Value};
use std::io::Write;
use std::process::Stdio;

/// Exercise the Keeper adapter against a two-host roster, optionally missing one receipt.
fn proof(required: &str, second_covers: bool) -> Value {
    let mut command = test_python::command();
    let mut child = command
        .args([
            "-c",
            "import json, sys; from plangraph.keeper.evidence import host_sync_deploy_ref; print(json.dumps(host_sync_deploy_ref(*json.load(sys.stdin))))",
        ])
        .env("PG_KEEPER_POLICY_BIN", env!("CARGO_BIN_EXE_plangraph"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let second = second_covers.then(|| json!(["release-two", ["landed"], ["plangraph"]]));
    let input = json!([
        {"description": required},
        {"host-one": ["release-one", ["landed"], ["plangraph"]], "host-two": second},
        ["landed"],
        ["bin:plangraph"],
    ]);
    write!(child.stdin.take().unwrap(), "{input}").unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn host_sync_proof_requires_every_named_host() {
    assert!(proof("Deploy-Hosts: host-two", false).is_null());
    assert!(proof("Deploy-Hosts: host-one, host-two", false).is_null());
    let covered = proof("Deploy-Hosts: host-one", false);
    assert_eq!(covered["hosts"], json!({"host-one": "release-one"}));
    assert_eq!(covered["binaries"], json!({"host-one": ["bin:plangraph"]}));
    assert!(proof("No explicit hosts", false).is_null());
}

/// Words outside the roster cannot narrow deployment scope or block a named host's proof.
#[test]
fn deploy_host_prose_is_resolved_against_the_registered_hosts() {
    let named = proof("Deploy-Hosts: host-one for the next rollout", false);
    assert_eq!(named["hosts"], json!({"host-one": "release-one"}));
    assert!(proof("Deploy-Hosts: for the next rollout", false).is_null());
    assert_eq!(
        proof("Deploy-Hosts: for the next rollout", true)["hosts"],
        json!({"host-one": "release-one", "host-two": "release-two"})
    );
}

#[test]
fn pending_deploy_includes_the_named_host_without_a_report() {
    let output = test_python::command()
        .args([
            "-c",
            r#"
import json
from plangraph.keeper.store_close import CloseMixin

class Store(CloseMixin):
    def _frozen_release_coverage(self, item):
        return {'host-one': None, 'host-two': None, 'host-three': None}
    def _evidence(self, key):
        return []

print(json.dumps(Store()._deploy_pending(
    {'key': 'demo:H-1', 'description': 'Deploy-Hosts: host-one, host-two for the rollout'},
    ['rust/example/src/main.rs'], None)))
"#,
        ])
        .env("PG_KEEPER_POLICY_BIN", env!("CARGO_BIN_EXE_plangraph"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        json!(["host-one:bin:example", "host-two:bin:example"])
    );
}

/// An unnamed deployment needs the landing on every registered release.
#[test]
fn host_sync_proof_covers_the_merge_on_three_registered_releases() {
    let merge = "a".repeat(40);
    let release_ids = ["b".repeat(40), "c".repeat(40), "d".repeat(40)];
    let hosts = ["fixture-primary", "fixture-builder", "fixture-peer"];
    let coverage: serde_json::Map<String, Value> = hosts
        .iter()
        .zip(&release_ids)
        .map(|(host, revision)| {
            (
                (*host).into(),
                json!([revision, [&merge, revision], ["plangraph"]]),
            )
        })
        .collect();
    let run = |coverage: &serde_json::Map<String, Value>| {
        let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_plangraph"))
            .args(["keeper-policy", "host-sync-proof"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let request = json!({"named": [], "coverage": coverage, "landings": [&merge],
                             "targets": ["bin:plangraph"]});
        write!(child.stdin.take().unwrap(), "{request}").unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{output:?}");
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    let proof = run(&coverage);
    assert_eq!(proof["source"], "host-sync");
    assert_eq!(proof["landings"], json!([merge]));
    assert_eq!(proof["hosts"].as_object().unwrap().len(), 3);
    for (host, revision) in hosts.iter().zip(&release_ids) {
        assert_eq!(proof["hosts"][host], *revision);
        assert_eq!(proof["binaries"][host], json!(["bin:plangraph"]));
        let mut incomplete = coverage.clone();
        incomplete[*host][1] = json!([revision]);
        assert!(run(&incomplete).is_null());
    }
}
