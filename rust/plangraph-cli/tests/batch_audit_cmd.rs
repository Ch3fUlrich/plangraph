use serde_json::{json, Value};
use std::fs::{self, File};
use std::path::Path;
use std::process::Command;
use std::time::{Duration, SystemTime};

const HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const OLD: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn evidence(root: &Path, name: &str, body: &str, age: u64) {
    let path = root.join(name);
    fs::write(&path, body).unwrap();
    File::open(path)
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(age))
        .unwrap();
}

fn writer(name: &str, lane_log: Option<&str>, seats: Value, fix_round: Option<&str>) -> Value {
    json!({
        "host": "fixture-host", "writer_session": name,
        "status": format!("{name}.status"), "last_lane_log": lane_log,
        "completed_seats": seats, "last_fix_round": fix_round,
    })
}

#[test]
fn batch_audit_reports_missing_failed_and_unhandled_exact_head_reviews() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for name in [
        "missing", "accepted", "empty", "findings", "handled", "young", "mixed",
    ] {
        evidence(
            root,
            &format!("{name}.status"),
            &format!("{name} DONE\nHEAD: {HEAD}\nREVIEW: none\n"),
            if name == "young" { 10 } else { 1900 },
        );
    }
    evidence(
        root,
        "accepted.out",
        &format!("HEAD: {HEAD}\nVERDICT: ACCEPT\n"),
        1850,
    );
    evidence(
        root,
        "old.out",
        &format!("HEAD: {OLD}\nVERDICT: ACCEPT\n"),
        1850,
    );
    evidence(root, "empty.out", "", 1840);
    evidence(
        root,
        "findings.out",
        &format!("HEAD: {HEAD}\nVERDICT: REQUEST_CHANGES\n"),
        1830,
    );
    evidence(root, "handled.fix", "received", 1750);
    evidence(
        root,
        "new-accept.out",
        &format!("HEAD: {HEAD}\nVERDICT: ACCEPT\n"),
        1800,
    );
    evidence(
        root,
        "new-head.status",
        &format!("HEAD: {HEAD}\nREVIEW: none\nVERDICT: ACCEPT\n"),
        1900,
    );
    evidence(root, "lane.out", &format!("WRITER_HEAD {OLD}\n"), 2100);
    evidence(root, "late-lane.out", &format!("WRITER_HEAD {OLD}\n"), 1700);
    evidence(
        root,
        "old-head.status",
        &format!("HEAD: {HEAD}\nREVIEW: none\n"),
        1900,
    );
    let manifest = json!([
        writer(
            "missing",
            None,
            json!([{"head": OLD, "output": "old.out"}]),
            None
        ),
        writer(
            "accepted",
            None,
            json!([{"head": HEAD, "output": "accepted.out"}]),
            None
        ),
        writer(
            "empty",
            None,
            json!([{"head": HEAD, "output": "empty.out"}]),
            None
        ),
        writer(
            "findings",
            None,
            json!([{"head": HEAD, "output": "findings.out"}]),
            None
        ),
        writer(
            "handled",
            None,
            json!([{"head": HEAD, "output": "findings.out"}]),
            Some("handled.fix")
        ),
        writer("new-head", Some("lane.out"), json!([]), None),
        writer("old-head", Some("late-lane.out"), json!([]), None),
        writer("young", None, json!([]), None),
        writer(
            "mixed",
            None,
            json!([{ "head": HEAD, "output": "findings.out" }, { "head": HEAD, "output": "new-accept.out" }]),
            None
        ),
    ]);
    let manifest_path = root.join("batch-audit.json");
    fs::write(&manifest_path, manifest.to_string()).unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_plangraph"))
        .args(["batch", "audit", "--manifest"])
        .arg(&manifest_path)
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    let rows: Vec<Value> = serde_json::from_slice(&result.stdout).unwrap();
    let reasons: Vec<_> = rows
        .iter()
        .map(|r| {
            (
                r["writer_session"].as_str().unwrap(),
                r["reason"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        reasons,
        [
            ("missing", "no_counted_seat"),
            ("empty", "seat_failed"),
            ("findings", "findings_unhandled"),
            ("new-head", "no_counted_seat"),
            ("mixed", "findings_unhandled")
        ]
    );
    assert_eq!(rows[0]["last_seat_output"], "old.out");
    assert_eq!(rows[0]["host"], "fixture-host");
    assert_eq!(rows[0]["head"], HEAD);
    assert_eq!(rows[1]["last_seat_output"], "empty.out");

    let digest = || {
        Command::new(env!("CARGO_BIN_EXE_plangraph"))
            .arg("resume-digest")
            .arg(root)
            .output()
            .unwrap()
    };
    let handoff = digest();
    assert!(handoff.status.success());
    let handoff = String::from_utf8(handoff.stdout).unwrap();
    let audit_line = handoff
        .lines()
        .find_map(|line| line.strip_prefix("batch audit alerts: "))
        .unwrap();
    let handoff_rows: Vec<Value> = serde_json::from_str(audit_line).unwrap();
    assert_eq!(handoff_rows.len(), rows.len());
    for (handoff_row, row) in handoff_rows.iter().zip(&rows) {
        assert_eq!(handoff_row["head"], row["head"]);
        assert_eq!(handoff_row["writer_session"], row["writer_session"]);
        assert_eq!(handoff_row["reason"], row["reason"]);
    }

    fs::create_dir(root.join("waits")).unwrap();
    fs::write(
        root.join("waits/review.json"),
        r#"{"outcome":"green","detail":"fixture complete"}"#,
    )
    .unwrap();
    fs::write(manifest_path, "malformed audit manifest").unwrap();
    let handoff = digest();
    assert!(handoff.status.success());
    let handoff = String::from_utf8(handoff.stdout).unwrap();
    assert!(handoff.contains("batch audit error: invalid manifest"));
    assert!(handoff.contains("wait review: green fixture complete"));
}
