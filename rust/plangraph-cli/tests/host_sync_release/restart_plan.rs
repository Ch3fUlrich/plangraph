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
            process(10, repo, 1, serde_json::json!([])),
            process(11, repo, 1, serde_json::json!(["run-busy"])),
            process(12, &other, installed_at_ms + 1, serde_json::json!([])),
            process(13, repo, installed_at_ms + 1, serde_json::json!([])),
            process(14, repo, 1, serde_json::Value::Null),
            process(15, repo, installed_at_ms, serde_json::json!([])),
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
    apply(home, repo, head, installed_at_ms);
}

/// `--apply-release-restart` restarts the unit of an idle process older than the install,
/// drains a busy one without touching its unit, and restarts it once its runs have ended.
fn apply(home: &Path, repo: &Path, head: &str, installed_at_ms: u64) {
    use std::os::unix::fs::PermissionsExt;
    let bin = home.join("fake-bin");
    fs::create_dir_all(&bin).unwrap();
    let systemctl = bin.join("systemctl");
    fs::write(
        &systemctl,
        "#!/bin/sh\necho \"$*\" >> \"$HOME/systemctl.log\"\ncase \"$*\" in *broken.service*) echo 'Job failed' >&2; exit 1;; esac\n",
    )
    .unwrap();
    fs::set_permissions(&systemctl, fs::Permissions::from_mode(0o755)).unwrap();
    let log = home.join("systemctl.log");
    let calls = || fs::read_to_string(&log).unwrap_or_default();
    let inventory = home.join("apply-inventory.json");
    let row = |pid: u32, started_at_ms: u64, runs: &[&str], unit: Option<&str>| {
        let mut row = serde_json::json!({ "pid": pid, "checkout": repo,
            "started_at_ms": started_at_ms, "active_runs": runs });
        if let Some(unit) = unit {
            row["unit"] = unit.into();
        }
        row
    };
    let run = |verb: &str, rows: &[serde_json::Value]| {
        fs::write(&inventory, serde_json::to_vec(rows).unwrap()).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_plangraph"))
            .args(["host-sync", verb])
            .env_clear()
            .env("HOME", home)
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .arg(repo)
            .arg(head)
            .arg(&inventory)
            .output()
            .unwrap();
        let plan: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap_or_default();
        (output.status.code(), plan)
    };
    let results = |plan: &serde_json::Value, field: &str| -> Vec<String> {
        plan["processes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row[field].as_str().unwrap_or("-").to_owned())
            .collect()
    };
    let old = 1;
    let mut rows = vec![
        row(20, old, &[], Some("pg-idle.service")),
        row(21, old, &["run-busy"], Some("pg-busy.service")),
        row(22, old, &[], None),
        row(23, old, &[], Some("pg-shared.service")),
        row(24, old, &["run-live"], Some("pg-shared.service")),
        row(25, old, &[], Some("broken.service")),
        row(26, installed_at_ms + 1, &[], Some("pg-new.service")),
    ];

    let (code, plan) = run("--plan-release-restart", &rows);
    assert_eq!(code, Some(0), "{plan}");
    assert_eq!(results(&plan, "result"), ["-"; 7]);
    assert_eq!(calls(), "", "planning restarted a unit");

    let (code, plan) = run("--apply-release-restart", &rows);
    assert_eq!(code, Some(1), "a failed restart exits non-zero: {plan}");
    assert_eq!(
        results(&plan, "result"),
        [
            "restarted",
            "drained",
            "hold_no_restart_path",
            "hold_unit_busy",
            "drained",
            "restart_failed: systemctl exit status: 1: Job failed",
            "keep",
        ]
    );
    assert_eq!(
        plan["processes"][1]["active_runs"],
        serde_json::json!(["run-busy"])
    );
    assert_eq!(
        calls(),
        "--user restart -- broken.service\n--user restart -- pg-idle.service\n",
        "only idle units older than the install restart; drained ones are not touched"
    );

    // The busy process's run ended; a later run restarts it.
    fs::remove_file(&log).unwrap();
    rows.truncate(2);
    rows[0] = row(30, installed_at_ms + 5, &[], Some("pg-idle.service"));
    rows[1] = row(21, old, &[], Some("pg-busy.service"));
    let (code, plan) = run("--apply-release-restart", &rows);
    assert_eq!(code, Some(0), "{plan}");
    assert_eq!(results(&plan, "result"), ["keep", "restarted"]);
    assert_eq!(calls(), "--user restart -- pg-busy.service\n");

    let (code, _) = run(
        "--apply-release-restart",
        &[row(40, old, &[], Some("--now"))],
    );
    assert_eq!(code, Some(1), "an option-like unit name is refused");
}
