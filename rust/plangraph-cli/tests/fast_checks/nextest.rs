use super::{fast_checks_with_fixture_target, git};
use pg_worker_core::executable_test_support::write_script;
use std::fs;

/// Inventory validation uses the admitted Cargo and rejects a harness that lists no cases.
#[test]
fn fast_checks_stop_before_tests_when_nextest_cannot_list_the_harness() {
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    git(root, &["init", "-q"]);
    fs::create_dir_all(root.join("tools")).unwrap();
    fs::write(root.join("tools/ci_select.py"), "").unwrap();
    fs::create_dir_all(root.join("rust/demo/src")).unwrap();
    fs::create_dir_all(root.join("rust/demo/tests")).unwrap();
    fs::write(root.join("rust/demo/src/lib.rs"), "").unwrap();
    fs::write(root.join("rust/demo/tests/custom.rs"), "fn main() {}\n").unwrap();
    fs::write(
        root.join("rust/Cargo.toml"),
        "[workspace]\nmembers = ['demo']\n",
    )
    .unwrap();
    fs::write(
        root.join("rust/demo/Cargo.toml"),
        "[package]\nname = 'demo'\n[[test]]\nname = 'custom'\nharness = false\n",
    )
    .unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "base"]);
    fs::create_dir_all(root.join(".github/workflows")).unwrap();
    fs::write(root.join(".github/workflows/new.yml"), "jobs: {}\n").unwrap();
    git(root, &["add", ".github"]);
    let tools = tempfile::tempdir().unwrap();
    let calls = tools.path().join("commands");
    let cargo_home = tools.path().join("cargo-home");
    let cargo_bin = cargo_home.join("bin");
    fs::create_dir_all(&cargo_bin).unwrap();
    write_script(
        tools.path(),
        "python3",
        "#!/bin/sh\ncase \"$1\" in tools/ci_select.py) echo rust=false;; esac\n",
    );
    write_script(
        &cargo_bin,
        "cargo",
        r#"#!/bin/sh
printf '%s\n' "$*" >> "$OBSERVED_CARGO"
if [ "$1:$2:$3" = "nextest:list:--workspace" ]; then
    printf '{"rust-suites":{"demo::custom":{"testcases":{%s}}}}\n' "$NEXT_LISTED_CASE"
    exit 0
fi
if [ "$1" = metadata ]; then
    printf '%s\n' "$FIXTURE_CARGO_METADATA"
    exit 0
fi
exit 0
"#,
    );
    let path = std::env::join_paths(
        std::iter::once(tools.path().to_path_buf())
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let metadata = serde_json::json!({
        "packages": [{"name": "demo", "manifest_path": root.join("rust/demo/Cargo.toml")}]
    });
    let run = |cases| {
        fast_checks_with_fixture_target(&tools.path().join("target"))
            .current_dir(root)
            .args(["fast-checks", "--base", "HEAD"])
            .env("PATH", &path)
            .env("CARGO_HOME", &cargo_home)
            .env("CARGO", tools.path().join("absent-cargo"))
            .env("FIXTURE_CARGO_METADATA", metadata.to_string())
            .env("PLANGRAPH_STATE_DIR", tools.path().join("state"))
            .env("OBSERVED_CARGO", &calls)
            .env("NEXT_LISTED_CASE", cases)
            .output()
            .unwrap()
    };
    let red = run("");
    assert!(!red.status.success(), "{red:?}");
    let error = String::from_utf8_lossy(&red.stderr);
    assert!(error.contains("custom harness demo::custom"), "{red:?}");
    let commands = fs::read_to_string(&calls).unwrap();
    assert_eq!(commands.lines().count(), 2, "{commands}");
    assert!(
        commands.starts_with("nextest list --workspace "),
        "{commands}"
    );
    assert!(commands.lines().last().unwrap().starts_with("metadata "));
    let green = run(r#""named":{"ignored":false}"#);
    assert!(green.status.success(), "{green:?}");
}
