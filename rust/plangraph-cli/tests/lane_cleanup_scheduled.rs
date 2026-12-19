//! Daily lane cleanup runs the recorded probe and branch cleanup in one invocation.
#![cfg(unix)]

mod lane_support;
use lane_support::Fixture;

/// An ended probe is closed before eligible branch deletions are evaluated.
#[test]
fn scheduled_cleanup_closes_probes_before_sweeping_branches() {
    let f = Fixture::new();
    let head = f.lane("lane/probe", "main", "probe.txt", "probe\n");
    f.main_ff("lane/probe");
    f.hook_on(true);
    let output = f.cli(&[
        "lane-cleanup",
        "record-probe",
        "--state",
        f.state.to_str().unwrap(),
        "--gh-repo",
        "fixture/origin",
        "--pr",
        "1",
        "--head",
        &head,
        "--run-id",
        "11",
    ]);
    assert!(output.status.success(), "{output:?}");
    f.set(
        "pr-1.json",
        &format!(r#"{{"state":"OPEN","headRefOid":"{head}"}}"#),
    );
    f.set(
        "run-11.json",
        &format!(r#"{{"status":"completed","headSha":"{head}"}}"#),
    );
    let (code, text) = f.cleanup(&["--apply", "--close-probes"]);
    assert_eq!(code, 0, "{text}");
    let close = text.find("probe #1 run 11 closed").expect(&text);
    let delete = text.find("merged deleted").expect(&text);
    assert!(close < delete, "{text}");
    assert!(f.heads().is_empty(), "{text}");
}
