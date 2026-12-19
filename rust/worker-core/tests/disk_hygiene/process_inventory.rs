use super::{aged_rust_target, fixture, run_pressure_cli};

/// Denied survivors fence both initial ranking and subsequent candidate removals.
#[test]
fn unreadable_reader_inventory_stops_cleanup_and_projection() {
    use serde_json::{json, Value};
    let (tmp, repo, root) = fixture();
    let paths = ["clean", "dirty"].map(|name| aged_rust_target(&root.join(name), 8192));
    let complete =
        json!({"version":1,"cwds":[],"open_paths":[],"cargo_targets":[],"vanished_processes":1});
    let mut incomplete = complete.clone();
    incomplete["skipped_processes"] = json!(2);
    for (state, mode, late) in [
        ("initial-apply", "--apply", false),
        ("late-apply", "--apply", true),
        ("initial-dry", "--dry-run", false),
        ("late-dry", "--dry-run", true),
    ] {
        let script = if late {
            format!("#!/bin/sh\nif [ -e \"$0.seen\" ]; then echo '{incomplete}'; else touch \"$0.seen\"; echo '{complete}'; fi\n")
        } else {
            format!("#!/bin/sh\necho '{incomplete}'\n")
        };
        let reader = pg_worker_core::executable_test_support::write_script(
            tmp.path(),
            &format!("reader-{state}"),
            &script,
        );
        let output = run_pressure_cli(tmp.path(), &repo, &root, &reader, state, mode);
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(report["actions"].as_array().unwrap().is_empty(), "{report}");
        for path in &paths {
            assert!(path.is_dir(), "{report}");
            assert!(
                report["kept"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|row| row["path"] == path.to_str().unwrap()
                        && row["reason"] == "probe_unavailable"),
                "{report}"
            );
        }
        assert!(report["process_reader"]
            .as_str()
            .unwrap()
            .contains("2 unreadable processes"));
        assert_eq!(output.status.code(), Some(i32::from(mode == "--apply")));
    }
}
