//! The Windows replay command reads both Windows legs from the real CI workflow.
use std::io::Write;
use std::process::{Command, Output, Stdio};

fn replay(source: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_pg-spawnd"))
        .arg("windows-ci-commands")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(source.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn windows_replay_covers_the_spawn_and_worker_core_legs() {
    let output = replay(include_str!("../../../.github/workflows/tests.yml"));
    assert!(output.status.success(), "{output:?}");
    let commands: Vec<Vec<String>> = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        commands,
        [
            &["cargo", "test", "-p", "pg-spawnd", "--no-fail-fast"][..],
            &[
                "cargo",
                "test",
                "--locked",
                "-p",
                "plangraph-cli",
                "--test",
                "setup_contract",
                "--no-fail-fast",
            ][..],
            &["cargo", "test", "-p", "pg-worker-core", "--no-fail-fast"][..],
        ]
    );
}

#[test]
fn windows_replay_refuses_a_second_leg_without_cargo_tests() {
    let output = replay("jobs:\n  rust-windows:\n    steps:\n      - run: cargo test -p pg-spawnd\n  rust-windows-core:\n    steps:\n      - run: echo missing cargo tests\n");
    assert!(!output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("zero tests"));
}

#[test]
fn windows_replay_accepts_bare_cargo_test_and_ascii_spacing() {
    let output = replay(
        "jobs:\n  rust-windows:\n    steps:\n      - run: |\n          cargo testing\n          cargo test\n          cargo\t test --lib\n",
    );
    assert!(output.status.success(), "{output:?}");
    let commands: Vec<Vec<String>> = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        commands,
        [&["cargo", "test"][..], &["cargo", "test", "--lib"][..]]
    );
}

/// Reject malformed workflow structures and arguments before producing remote command vectors.
#[test]
fn windows_replay_refuses_malformed_steps_and_unsupported_arguments() {
    for (workflow, reason) in [
        ("jobs: [", "cannot parse tests.yml"),
        (
            "jobs:\n  rust-windows:\n    steps:\n      - run: cargo test -p fixture\n      - invalid-step\n",
            "invalid step",
        ),
        (
            "jobs:\n  rust-windows:\n    steps:\n      - run: cargo test --test 'two words'\n",
            "unsafe Windows Cargo argument",
        ),
    ] {
        let output = replay(workflow);
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(reason),
            "{output:?}"
        );
    }
}
