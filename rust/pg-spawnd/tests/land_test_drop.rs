//! The Rust test inventory the commit gate's lane-only test report reads: `pg-spawnd
//! test-inventory` must name exactly the tests the cargo harness of a target lists.
use std::{
    ffi::{OsStr, OsString},
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

/// The Cargo-built binary's directory, prepended to PATH so `pg-spawnd` names it.
fn spawnd_path() -> OsString {
    let dir = Path::new(env!("CARGO_BIN_EXE_pg-spawnd"))
        .parent()
        .unwrap()
        .to_path_buf();
    std::env::join_paths(
        std::iter::once(dir)
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())),
    )
    .unwrap()
}

/// The first `pg-spawnd` on `path`, as a PATH lookup selects it.
fn resolve_on_path(path: &OsStr) -> Option<PathBuf> {
    let name = format!("pg-spawnd{}", std::env::consts::EXE_SUFFIX);
    std::env::split_paths(path)
        .map(|dir| dir.join(&name))
        .find(|candidate| candidate.is_file())
}

/// A subprocess with the Cargo-built binary's directory on its PATH.
fn spawnd() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_pg-spawnd"));
    command.env("PATH", spawnd_path());
    command
}

fn inventory(source: &[u8]) -> Vec<String> {
    let mut child = spawnd()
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

#[test]
fn positive_subprocess_path_resolves_to_the_cargo_binary() {
    let path = spawnd_path();
    let resolved = resolve_on_path(&path).expect("pg-spawnd on the prepended PATH");
    assert_eq!(
        resolved.canonicalize().unwrap(),
        Path::new(env!("CARGO_BIN_EXE_pg-spawnd"))
            .canonicalize()
            .unwrap(),
        "pg-spawnd must resolve to the Cargo-built binary"
    );
    let command = spawnd();
    assert_eq!(
        command
            .get_envs()
            .find(|(name, _)| *name == OsStr::new("PATH"))
            .and_then(|(_, value)| value),
        Some(path.as_os_str()),
        "every positive subprocess carries the prepended PATH"
    );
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
    let mut child = spawnd()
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
