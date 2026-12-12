//! Exercise the same reporter invoked by the nextest job.
use std::{fs, process::Command};

#[test]
fn reports_tests_above_sixty_percent_and_reports_missing_junit() {
    let temp = tempfile::tempdir().unwrap();
    let junit = temp.path().join("junit.xml");
    let report = temp.path().join("timing.json");
    let config = concat!(env!("CARGO_MANIFEST_DIR"), "/../.config/nextest.toml");
    fs::write(
        &junit,
        r#"<testsuites><testsuite>
        <testcase classname="example" name="long &amp; green" time="127"/>
        <testcase classname="example" name="short" time="100"/>
        <testcase classname="example" name="at threshold" time="108"/>
        <testcase classname="example" name="failed" time="170"><failure>failed</failure></testcase>
        </testsuite></testsuites>"#,
    )
    .unwrap();
    let run = || {
        let out = Command::new(env!("CARGO_BIN_EXE_plangraph"))
            .args(["ci-watch", "--junit-summary", config])
            .arg(&junit)
            .arg(&report)
            .args(["123", "2", "0123456789012345678901234567890123456789"])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let doc: serde_json::Value = serde_json::from_slice(&fs::read(&report).unwrap()).unwrap();
        (String::from_utf8(out.stdout).unwrap(), doc)
    };
    let (markdown, document) = run();
    assert!(markdown.contains("long &amp; green"));
    assert!(markdown.contains("127.000 s of 180.000 s"));
    for name in ["short", "at threshold", "failed"] {
        assert!(!markdown.contains(name));
    }
    assert_eq!(document["timing"]["test_count"], 3);
    assert_eq!(document["timing"]["slow"].as_array().unwrap().len(), 1);
    assert_eq!(document["attempt"], 2);
    fs::remove_file(&junit).unwrap();
    let (markdown, document) = run();
    assert!(markdown.contains("JUnit file is missing"));
    assert_eq!(document["timing"]["status"], "missing");
    assert!(document["timing"].get("test_count").is_none());
}
