use std::{fs, path::Path, process::Command};

pub(super) fn verify(home: &Path, repo: &Path, stamp: &Path, head: &str, base: &str) {
    let inventory = home.join("inventory.json");
    let process = |pid, checkout: &Path, started_at_ms, active_runs| {
        serde_json::json!({ "pid": pid, "checkout": checkout, "started_at_ms": started_at_ms,
                           "active_runs": active_runs })
    };
    let installed_at_ms = fs::metadata(stamp)
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let other = home.join("other");
    fs::create_dir(&other).unwrap();
    let missing = home.join("missing-checkout");
    assert!(missing.is_absolute() && !missing.exists());
    fs::write(
        &inventory,
        serde_json::to_vec(&[
            process(10, &repo, 1, serde_json::json!([])),
            process(11, &repo, 1, serde_json::json!(["run-busy"])),
            process(12, &other, installed_at_ms + 1, serde_json::json!([])),
            process(13, &repo, installed_at_ms + 1, serde_json::json!([])),
            process(14, &repo, 1, serde_json::Value::Null),
            process(15, &repo, installed_at_ms, serde_json::json!([])),
            process(16, &missing, 1, serde_json::json!([])),
        ])
        .unwrap(),
    )
    .unwrap();
    let restart_plan = |head: &str| {
        Command::new(env!("CARGO_BIN_EXE_plangraph"))
            .args(["host-sync", "--plan-release-restart"])
            .env_clear()
            .env("HOME", home)
            .env("PATH", "/usr/bin:/bin")
            .arg(repo)
            .arg(head)
            .arg(&inventory)
            .output()
            .unwrap()
    };
    let planned = restart_plan(head);
    assert!(planned.status.success(), "{planned:?}");
    let plan: serde_json::Value = serde_json::from_slice(&planned.stdout).unwrap();
    assert_eq!(plan["head"], head);
    assert_eq!(plan["installed_at_ms"], installed_at_ms);
    let rows = plan["processes"].as_array().unwrap();
    assert_eq!(
        rows.iter()
            .map(|row| row["action"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "restart",
            "drain",
            "refuse_checkout",
            "keep",
            "hold_unknown_work",
            "hold_ambiguous_start",
            "hold_unknown_checkout",
        ]
    );
    assert_eq!(rows[1]["active_runs"], serde_json::json!(["run-busy"]));
    assert_eq!(restart_plan(base).status.code(), Some(1));
}
