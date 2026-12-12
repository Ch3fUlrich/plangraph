use std::process::Command;

#[test]
fn weekly_report_requires_a_repository_and_explicit_sources() {
    let output = Command::new(env!("CARGO_BIN_EXE_plangraph"))
        .arg("five-numbers")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("five-numbers: five-numbers REPO EVIDENCE_DIR"),
        "{:?}",
        output
    );
}
