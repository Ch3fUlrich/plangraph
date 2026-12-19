//! Exercise plan launch arguments at the installed CLI boundary.
#![cfg(unix)]

use serde_json::{json, Value};
use std::{fs, path::Path, process::Command};

const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";

/// Use a recording adapter so the tests never start a model or contact a host.
fn fixture(root: &Path) -> Command {
    let adapter = root.join("adapter");
    pg_worker_core::executable_test_support::write_private_executable(
        &adapter,
        "#!/bin/sh\nprintf '%s\\0' \"$@\" > \"$2/args\"\nprintf '%s\\n' \"$PG_PLAN_TEST_RECEIPT\"\n",
    );
    let mut command = Command::new(env!("CARGO_BIN_EXE_pg-spawnd"));
    command
        .current_dir(root)
        .env("PG_PLAN_TEST_RECEIPT", r#"{"run_id":"run-fixture"}"#)
        .env("PG_SPAWND_ADAPTER", adapter)
        .env("PLANGRAPH_SPAWN_STATE", root);
    command
}

/// Run Git in a disposable checkout with a fixture identity.
fn git(root: &Path, args: &[&str]) -> String {
    let output = pg_worker_core::workspace_resolver::git_command(root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", root.join("absent-config"))
        .env("GIT_AUTHOR_NAME", "Fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.test")
        .env("GIT_COMMITTER_NAME", "Fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.test")
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

/// Verify that a seat sends the complete part identity to automatic seat routing.
#[test]
fn seat_start_forwards_the_full_part_to_the_placement_adapter() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    git(root, &["init", "-q"]);
    git(root, &["commit", "--allow-empty", "-qm", "part"]);
    let head = git(root, &["rev-parse", "HEAD"]);
    let card = json!({
        "item_keys": ["demo:FIRST", "demo:SECOND"],
        "diff_ref": {"repo":root, "base":"origin/main", "head": head}
    });
    fs::write(root.join("card.json"), card.to_string()).unwrap();
    fs::write(root.join("prompt.md"), "Review this part.").unwrap();
    let receipt = json!({"seat_group":"seats-fixture", "seats":[{
        "run_id":"run-fixture", "item_keys":card["item_keys"], "head_sha":head
    }]});
    let refused = fixture(root)
        .args(["seat", "start", "card.json", "prompt.md"])
        .output()
        .unwrap();
    assert_eq!(refused.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&refused.stderr).contains("requires fast-checks stamp"));
    assert!(!root.join("args").exists());
    pg_worker_core::fast_check_stamp::publish(
        root,
        &head,
        &[pg_worker_core::fast_check_stamp::Check {
            label: "fixture".into(),
            rc: 0,
            seconds: 0.0,
        }],
    )
    .unwrap();
    let output = fixture(root)
        .env("PG_PLAN_TEST_RECEIPT", receipt.to_string())
        .args(["seat", "start", "card.json", "prompt.md"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        receipt
    );
    let args = fs::read_to_string(root.join("args")).unwrap();
    let args: Vec<_> = args.trim_end_matches('\0').split('\0').collect();
    assert_eq!(args[2], "spawn");
    assert!(args.windows(2).any(|pair| pair == ["--role", "review"]));
    assert!(args.contains(&"--seats"));
    assert!(args
        .windows(2)
        .any(|pair| pair == ["--prompt-file", "prompt.md"]));
    assert!(!args
        .iter()
        .any(|arg| matches!(*arg, "--host" | "--leg" | "--model")));
    let index = args.iter().position(|arg| *arg == "--card").unwrap();
    let sent: Value = serde_json::from_str(args[index + 1]).unwrap();
    assert_eq!(sent["item_key"], "demo:FIRST");
    assert_eq!(sent["item_keys"], card["item_keys"]);
    assert_eq!(sent["diff_ref"], card["diff_ref"]);
}

/// Verify that a writer starts with an unpinned route and the selected checkout.
#[test]
fn writer_start_uses_spawner_admission_without_host_or_leg_overrides() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let card = json!({"item_key":"demo:FIRST", "cwd":root});
    fs::write(root.join("card.json"), card.to_string()).unwrap();
    fs::write(root.join("brief.md"), "Implement this item.").unwrap();
    let output = fixture(root)
        .args(["writer", "start", "card.json", "brief.md"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let args = fs::read_to_string(root.join("args")).unwrap();
    let args: Vec<_> = args.trim_end_matches('\0').split('\0').collect();
    assert_eq!(args[2], "spawn");
    assert!(args.windows(2).any(|pair| pair == ["--role", "implement"]));
    assert!(!args
        .iter()
        .any(|arg| matches!(*arg, "--host" | "--leg" | "--model" | "--seats")));
    let index = args.iter().position(|arg| *arg == "--card").unwrap();
    let sent: Value = serde_json::from_str(args[index + 1]).unwrap();
    assert_eq!(sent, card);
}

/// Refuse a symbolic seat target before the adapter reads the prompt or starts admission.
#[test]
fn seat_start_refuses_an_unpinned_head() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let card = json!({"item_keys":["demo:FIRST"], "diff_ref":{"base":HEAD, "head":"HEAD"}});
    fs::write(root.join("card.json"), card.to_string()).unwrap();
    let output = fixture(root)
        .args(["seat", "start", "card.json", "prompt.md"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("full commit SHA"),
        "{output:?}"
    );
    assert!(!root.join("args").exists());
}
