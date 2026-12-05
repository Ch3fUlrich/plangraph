use super::*;
use crate::claude_dir::tests::{project, TempDir};
use crate::io::MockTransport;

fn caps() -> Capabilities {
    Capabilities::from_schema(include_str!("../tests/fixtures/memory.pg"))
}
fn env(state_home: &Path) -> Env {
    Env {
        home: "/srv".into(),
        state_home: Some(state_home.to_string_lossy().into_owned()),
        now: || 42,
    }
}
fn args(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}
const MEM: &str = "---\nname: n\nmetadata:\n  type: user\n---\nTerse.\n";
fn root() -> TempDir {
    let root = TempDir::new("cmd");
    let projects = root.0.join("projects");
    project(
        &projects,
        "/srv/code/plangraph",
        &[("a.md", MEM), ("MEMORY.md", "- a")],
    );
    std::fs::create_dir_all(projects.join("-srv-code-lost").join("memory")).unwrap();
    std::fs::write(projects.join("-srv-code-lost/memory/b.md"), MEM).unwrap();
    root
}
fn import_args(root: &TempDir, mode: &str) -> Vec<String> {
    let projects = root.0.join("projects");
    let manifest = root.0.join("manifest.json");
    args(&[
        "import",
        "--root",
        projects.to_str().unwrap(),
        "--actor",
        "importer@a",
        "--mode",
        mode,
        "--manifest",
        manifest.to_str().unwrap(),
    ])
}

#[test]
fn transport_is_needed_only_for_writing_commands() {
    let root = root();
    let e = env(&root.0);
    assert_eq!(
        wants_transport(&import_args(&root, "offline"), &e),
        Some(false)
    );
    assert_eq!(
        wants_transport(&import_args(&root, "write"), &e),
        Some(true)
    );
    assert_eq!(
        wants_transport(&args(&["sync", "--actor", "a"]), &e),
        Some(false)
    );
    assert_eq!(
        wants_transport(&args(&["brief", "--project", "p"]), &e),
        Some(true)
    );
    assert_eq!(wants_transport(&args(&["recall"]), &e), None);
}
#[test]
fn offline_import_accounts_every_input_without_content() {
    let root = root();
    let out = run::<MockTransport>(None, &caps(), &import_args(&root, "offline"), &env(&root.0));
    assert_eq!(out.code, 2, "{out:?}");
    assert!(out
        .stdout
        .starts_with("offline inputs=2 verified=0 duplicate=0 retained_blocked=1 would_write=1"));
    let manifest = std::fs::read_to_string(root.0.join("manifest.json")).unwrap();
    assert!(manifest.contains("UnresolvedProject"));
    assert!(manifest.contains("\"excluded\": [\n        \"MEMORY.md\""));
    assert!(!manifest.contains("Terse."));
}
#[test]
fn write_import_with_a_project_map_verifies_both_directories() {
    let root = root();
    let mut a = import_args(&root, "write");
    a.extend(args(&["--project-map", "-srv-code-lost=lost"]));
    let mut m = Memory::new(MockTransport::default());
    let out = run(Some(&mut m), &caps(), &a, &env(&root.0));
    assert_eq!(out.code, 0, "{out:?}");
    assert!(out.stdout.contains("verified=2"));
    let again = run(Some(&mut m), &caps(), &a, &env(&root.0));
    assert!(again.stdout.contains("duplicate=2"));
    let refused = run::<MockTransport>(None, &caps(), &a, &env(&root.0));
    assert_eq!(refused, fail(1, "HttpUnconfigured"));
}
#[test]
fn scan_is_off_until_enabled_and_then_needs_the_transport() {
    let root = root();
    let e = env(&root.0);
    let scan = args(&[
        "sync",
        "--actor",
        "scanner@a",
        "--root",
        root.0.join("projects").to_str().unwrap(),
    ]);
    let out = run::<MockTransport>(None, &caps(), &scan, &e);
    assert_eq!((out.code, out.stdout.as_str()), (0, "SyncDisabled\n"));
    assert_eq!(
        run::<MockTransport>(None, &caps(), &args(&["sync-enable"]), &e).stdout,
        "SyncEnabled\n"
    );
    assert_eq!(wants_transport(&scan, &e), Some(true));
    assert_eq!(
        run::<MockTransport>(None, &caps(), &scan, &e),
        fail(1, "HttpUnconfigured")
    );
    let mut m = Memory::new(MockTransport::default());
    let ran = run(Some(&mut m), &caps(), &scan, &e);
    assert!(
        ran.stdout.contains("verified=1") && ran.stdout.contains("lag_s="),
        "{ran:?}"
    );
    let status = run::<MockTransport>(None, &caps(), &args(&["sync-status"]), &e);
    assert!(status.stdout.starts_with("enabled=true\n"));
    assert_eq!(retained_files("plangraph", &e), []);
    assert_eq!(retained_files("global", &e), []);
    assert_eq!(
        run::<MockTransport>(None, &caps(), &args(&["sync-disable"]), &e).stdout,
        "SyncDisabled\n"
    );
    assert_eq!(
        run::<MockTransport>(None, &caps(), &scan, &e).stdout,
        "SyncDisabled\n"
    );
}
#[test]
fn flag_errors_are_named() {
    let root = root();
    let e = env(&root.0);
    for (list, reason) in [
        (vec!["brief", "--project"], "MissingFlagValue"),
        (
            vec!["brief", "--project", "a", "--project", "b"],
            "DuplicateFlag",
        ),
        (vec!["brief", "--other", "a"], "InvalidFlag"),
        (vec!["brief", "--project", "a"], "HttpUnconfigured"),
        (vec!["submit", "--project", "a"], "MissingFlag"),
        (vec!["nothing"], "InvalidOperation"),
    ] {
        assert_eq!(
            run::<MockTransport>(None, &caps(), &args(&list), &e),
            fail(1, reason)
        );
    }
}
