use super::*;
use std::{path::PathBuf, process::Command};

const CHILD: &str = "PG_TEST_POST_RUN_CHECKOUT";

/// The host post-run entry point ignores its inherited target reservation and keeps the host-wide build guard.
#[test]
fn post_run_caps_inherited_target_only_when_host_builds_are_idle() {
    if let Some(checkout) = std::env::var_os(CHILD) {
        let target = PathBuf::from(std::env::var_os("CARGO_TARGET_DIR").unwrap());
        let pin = crate::cargo_build_target::Placement::legacy(target.clone());
        let report = post_run_cargo(Path::new(&checkout), &pin).unwrap();
        let idle = std::env::var("PG_TEST_POST_RUN_IDLE").unwrap() == "1";
        assert_eq!(!target.join("debug/artifact").exists(), idle, "{report:?}");
        assert_eq!(report.freed_bytes, if idle { 100 } else { 0 });
        return;
    }

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let checkout = root.join("checkout");
    let target = root.join("target");
    let reader = root.join("inventory");
    fs::create_dir(&checkout).unwrap();
    build_reader(&root, &reader);
    let module = module_path!().split_once("::").unwrap().1;
    let name = format!("{module}::post_run_caps_inherited_target_only_when_host_builds_are_idle");

    for (building, reference) in [(false, None), (true, None), (false, Some(&target))] {
        let profile = target.join("debug");
        fs::create_dir_all(&profile).unwrap();
        fs::write(profile.join(".cargo-lock"), []).unwrap();
        fs::write(profile.join("artifact"), [0; 100]).unwrap();
        fs::write(
            target.join("CACHEDIR.TAG"),
            crate::shared_target::CACHEDIR_SIGNATURE,
        )
        .unwrap();
        let legacy =
            serde_json::to_string(&(reference.into_iter().collect::<Vec<_>>(), building)).unwrap();
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name])
            .env(CHILD, &checkout)
            .env("CARGO_TARGET_DIR", &target)
            .env("PLANGRAPH_CARGO_TARGET_CAP_GB", "0")
            .env("PLANGRAPH_SPAWN_STATE", root.join("state"))
            .env("PG_PROCESS_INVENTORY", "reader")
            .env("PG_PROCESS_CWD_READER", &reader)
            .env(
                "PG_TEST_POST_RUN_IDLE",
                if building || reference.is_some() {
                    "0"
                } else {
                    "1"
                },
            )
            .env("PG_TEST_LEGACY_INVENTORY", legacy)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success() && stdout.contains("running 1 test"),
            "{stdout}\n{stderr}"
        );
    }
}

/// Compile a Rust fixture for the two process-reader modes without observing unrelated test builds.
fn build_reader(root: &Path, reader: &Path) {
    let source = root.join("inventory.rs");
    fs::write(
        &source,
        r#"
fn main() {
    match std::env::args().nth(1).as_deref() {
        Some("--references") => print!("{}", std::env::var("PG_TEST_LEGACY_INVENTORY").unwrap()),
        Some("--hygiene-references") => {
            let target = std::env::var_os("CARGO_TARGET_DIR").unwrap();
            print!(
                "{{\"version\":1,\"cwds\":[],\"open_paths\":[],\"cargo_targets\":[{:?}]}}",
                target.as_encoded_bytes(),
            );
        }
        _ => std::process::exit(2),
    }
}
"#,
    )
    .unwrap();
    let output = Command::new("rustc")
        .arg(&source)
        .arg("-o")
        .arg(reader)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}
