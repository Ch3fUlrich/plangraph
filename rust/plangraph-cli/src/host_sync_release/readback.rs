//! Read the active release receipt and verify the installed binaries.
use super::{
    binary_dir, git, object_id, reader_readback, restart_plan, stamp_path, state_path,
    verify_installed, Env, ReleaseReceipt, ReleaseStamp, ARTIFACT_RECEIPT_ENV,
};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs,
    io::{self, Read},
    path::Path,
};

/// Verify the activated checkout, release stamp and installed executable digests.
pub(super) fn readback(
    repo: &Path,
    expected: &str,
    home: &Path,
    keeper: bool,
    check_reader: bool,
) -> io::Result<serde_json::Value> {
    if !object_id(expected) {
        return Err(io::Error::other("expected a full checkout commit ID"));
    }
    let state = state_path(home);
    let lock = fs::File::open(state.join("release-install.lock"))?;
    lock.try_lock_shared()
        .map_err(|err| io::Error::other(format!("release install lock: {err}")))?;
    let release = ReleaseStamp::from_repo(repo)?;
    let head = &release.head;
    let tree = &release.rust_tree;
    if head != expected {
        return Err(io::Error::other(
            "checkout HEAD differs from the requested commit",
        ));
    }
    let stamp = stamp_path(&state, keeper);
    let mut stamp_file = fs::File::open(&stamp)?;
    let mut stamped_tree = String::new();
    stamp_file.read_to_string(&mut stamped_tree)?;
    if stamped_tree.trim() != tree {
        return Err(io::Error::other(
            "release stamp differs from the checkout Rust tree",
        ));
    }
    let receipt = ReleaseReceipt::load(&stamp, &release)?;
    verify_installed(&binary_dir(home), &receipt)?;
    super::claude_hooks::verify(repo, expected, home)?;
    if git(repo, &["rev-parse", "HEAD"])? != *head {
        return Err(io::Error::other(
            "checkout HEAD moved during release readback",
        ));
    }
    let (process_reader_current, process_reader_artifact_current) =
        reader_readback(check_reader, |_live| {
            #[cfg(target_os = "linux")]
            {
                super::process_reader::current(home, &receipt, _live)
            }
            #[cfg(not(target_os = "linux"))]
            {
                Ok(None)
            }
        })?;
    Ok(serde_json::json!({
        "status": "current",
        "schema": 1,
        "head": head,
        "build_head": receipt.build_head,
        "activated_head": receipt.activated_head(),
        "rust_tree": tree,
        "installed_at_ms": restart_plan::modified_ms(&stamp_file)?,
        "process_reader_current": process_reader_current,
        "process_reader_artifact_current": process_reader_artifact_current,
        "binaries": receipt.binaries.into_iter().map(|(name, artifact)| (name, artifact.sha256)).collect::<BTreeMap<_, _>>(),
    }))
}

/// Run the read-only release inspection from the host-sync CLI.
pub(in crate::host_sync) fn check(args: &[OsString]) -> i32 {
    let (repo, head, keeper) = match args {
        [repo, head] => (repo, head, false),
        [repo, head, flag] if flag == "--with-keeper-backup" => (repo, head, true),
        _ => {
            eprintln!(
                "usage: host-sync --check-release REPO HEAD|--current [--with-keeper-backup]"
            );
            return 2;
        }
    };
    let check_reader = !std::env::var_os(ARTIFACT_RECEIPT_ENV).is_some_and(|value| value == "1");
    let env = Env::from_process();
    let result = env
        .home
        .zip(head.to_str())
        .ok_or_else(|| io::Error::other("HOME and a full checkout commit ID are required"))
        .and_then(|(home, head)| {
            let repo = Path::new(repo);
            let receipt = if head == "--current" {
                current_readback(repo, &home, keeper, check_reader)
            } else {
                readback(repo, head, &home, keeper, check_reader)
            }?;
            super::rollout::check_mirrors(repo, &home, env.xdg_config_home.as_deref())?;
            Ok(receipt)
        });
    match result {
        Ok(receipt) => {
            println!("{receipt}");
            0
        }
        Err(error) => {
            eprintln!("FAIL release readback: {error}");
            1
        }
    }
}

/// Read back either installed release profile at the current checkout's commit.
pub(super) fn current_readback(
    repo: &Path,
    home: &Path,
    keeper: bool,
    check_reader: bool,
) -> io::Result<serde_json::Value> {
    let head = git(repo, &["rev-parse", "HEAD"])?;
    readback(repo, &head, home, keeper, check_reader).or_else(|error| {
        if keeper {
            Err(error)
        } else {
            readback(repo, &head, home, true, check_reader)
        }
    })
}
