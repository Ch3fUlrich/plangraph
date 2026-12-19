//! Readback for the user-installed process reader.
use super::{binary_dir, ReleaseReceipt};
use pg_worker_core::disk_runtime::read_hygiene_processes;
use std::{
    path::Path,
    time::{Duration, Instant},
};

const BINARY: &str = "pg-process-cwds";

/// Inspect the receipted user reader. The caller already verified its installed digest.
pub(super) fn current(home: &Path, receipt: &ReleaseReceipt, live: bool) -> Option<bool> {
    receipt.binaries.contains_key(BINARY).then(|| {
        !live
            || read_hygiene_processes(
                &binary_dir(home).join(BINARY),
                Instant::now() + Duration::from_secs(30),
            )
            .is_ok()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deploy_manifest::stamp::ArtifactRecord;
    use pg_worker_core::executable_test_support::write_executable;
    use std::fs;

    /// Check the user-installed artifact and probe its versioned inventory only on request.
    #[test]
    fn release_readback_rejects_process_reader_without_inventory_protocol() {
        let home = tempfile::tempdir().unwrap();
        let bin = super::super::binary_dir(home.path());
        fs::create_dir_all(&bin).unwrap();
        let path = bin.join(BINARY);
        let mut receipt = ReleaseReceipt {
            schema: 2,
            build_head: "a".repeat(40),
            activated_head: None,
            rust_tree: String::new(),
            binaries: Default::default(),
        };
        for (payload, valid) in [
            ("[[],false]", false),
            (
                r#"{"version":1,"cwds":[],"open_paths":[],"cargo_targets":[],"skipped_processes":2}"#,
                true,
            ),
        ] {
            write_executable(
                &path,
                format!("#!/bin/sh\n[ \"$1\" = --hygiene-references ] || exit 2\nprintf '%s\\n' '{payload}'\n"),
            );
            receipt.binaries.insert(
                BINARY.into(),
                ArtifactRecord {
                    sha256: crate::deploy_manifest::stamp::sha256_file(&path).unwrap(),
                    release_stamp: String::new(),
                },
            );
            super::super::verify_installed(&bin, &receipt).unwrap();
            assert_eq!(current(home.path(), &receipt, false), Some(true));
            assert_eq!(current(home.path(), &receipt, true), Some(valid));
        }
    }
}
