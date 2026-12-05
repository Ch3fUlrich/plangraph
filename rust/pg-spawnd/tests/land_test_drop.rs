//! The Rust test inventory the commit gate's lane-only test report reads: `pg-spawnd
//! test-inventory` must name exactly the tests the cargo harness of a target lists.
use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

fn inventory(source: &[u8]) -> Vec<String> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_pg-spawnd"))
        .arg("test-inventory")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(source).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

/// Looks like a test by name and text (`#[test]`) but carries no test attribute.
#[allow(dead_code)]
fn helper_named_like_a_test() -> &'static str {
    "#[test] fn not_collected() {}"
}

mod first {
    #[test]
    fn same_leaf() {
        assert!(!super::helper_named_like_a_test().is_empty());
    }
}

mod second {
    #[tokio::test]
    async fn same_leaf() {
        tokio::task::yield_now().await;
    }
}

#[test]
fn rust_test_inventory_matches_the_cargo_test_harness() {
    let source =
        std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/land_test_drop.rs"))
            .unwrap();
    let names = inventory(&source);

    let listed = Command::new(std::env::current_exe().unwrap())
        .args(["--list", "--format", "terse"])
        .output()
        .unwrap();
    assert!(
        listed.status.success(),
        "{}",
        String::from_utf8_lossy(&listed.stderr)
    );
    let mut harness: Vec<String> = String::from_utf8(listed.stdout)
        .unwrap()
        .lines()
        .filter_map(|line| line.strip_suffix(": test").map(str::to_owned))
        .collect();
    harness.sort();
    assert!(!harness.is_empty());
    assert_eq!(names, harness);
    for name in [
        "first::same_leaf",
        "second::same_leaf",
        "rust_test_inventory_matches_the_cargo_test_harness",
    ] {
        assert!(names.iter().any(|n| n == name), "{name}: {names:?}");
    }
    assert!(!names
        .iter()
        .any(|n| n.contains("helper_named_like_a_test") || n.contains("not_collected")));
}

#[test]
fn test_inventory_refuses_input_that_is_not_rust() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_pg-spawnd"))
        .arg("test-inventory")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"fn broken( {")
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("not Rust source"));
}
