#![cfg(target_os = "linux")]

use std::{path::PathBuf, process::Command};

/// Old consumers can still decode either of the binary's legacy argument modes.
#[test]
fn process_reader_legacy_modes_return_a_pair_or_refuse_incomplete_data() {
    for args in [&[][..], &["--references"][..]] {
        let result = Command::new(env!("CARGO_BIN_EXE_pg-process-cwds"))
            .args(args)
            .output()
            .unwrap();
        if result.status.success() {
            let (paths, _building): (Vec<PathBuf>, bool) =
                serde_json::from_slice(&result.stdout).unwrap();
            assert!(paths.iter().all(|path| path.is_absolute()));
        } else {
            assert!(result.stdout.is_empty(), "{result:?}");
            assert!(
                String::from_utf8_lossy(&result.stderr).starts_with("process inventory: "),
                "{result:?}"
            );
        }
    }
}

/// Both path-only cleanup entry points refuse an incomplete override response.
#[test]
fn process_reader_override_cannot_clear_legacy_cleanup_guards_with_partial_rows() {
    use pg_worker_core::disk_runtime::{process_references, processes};
    const CHILD: &str = "PG_TEST_INCOMPLETE_PROCESS_READER";
    if std::env::var_os(CHILD).is_some() {
        for probe in [processes, process_references] {
            let error = probe().unwrap_err();
            assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
            assert!(error.to_string().contains("2 unreadable processes"));
        }
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let reader = pg_worker_core::executable_test_support::write_script(
        tmp.path(),
        "reader",
        "#!/bin/sh\necho '[[],false,2]'\n",
    );
    let result = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "process_reader_override_cannot_clear_legacy_cleanup_guards_with_partial_rows",
        ])
        .env(CHILD, "1")
        .env("PG_PROCESS_INVENTORY", "reader")
        .env("PG_PROCESS_CWD_READER", reader)
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
}
