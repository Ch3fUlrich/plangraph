//! Build and publish the host tooling from the synchronized Rust tree.
use super::{is_executable, plan, Env};
use crate::deploy_manifest::stamp::{
    object_id, sha256_file, ArtifactRecord, ReleaseReceipt, ReleaseStamp, EXCEPTIONS_PATH,
};
use crate::deploy_manifest::MANIFEST_PATH;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs};

#[path = "host_sync_release/fleet.rs"]
pub(super) mod fleet;
#[path = "host_sync_release/projections.rs"]
mod projections;
#[path = "host_sync_release/refresh_main.rs"]
pub(super) mod refresh_main;
#[path = "host_sync_release/restart_plan.rs"]
mod restart_plan;
#[path = "host_sync_release/rollout.rs"]
pub(super) mod rollout;
pub(super) use restart_plan::{apply_run as apply_restart, run as plan_restart};

pub(super) use crate::deploy_manifest::stamp::git;

fn publish(source: &Path, destination: &Path) -> io::Result<String> {
    let mut staged = tempfile::NamedTempFile::new_in(destination.parent().unwrap())?;
    let mut input = fs::File::open(source)?;
    let mut digest = Sha256::new();
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let count = input.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        let bytes = &buffer[..count];
        staged.write_all(bytes)?;
        digest.update(bytes);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        staged
            .as_file()
            .set_permissions(fs::Permissions::from_mode(0o755))?;
    }
    staged.as_file().sync_all()?;
    staged.persist(destination).map_err(|err| err.error)?;
    if !is_executable(destination) {
        return Err(io::Error::other(format!(
            "{} is not executable",
            destination.display()
        )));
    }
    Ok(format!("{:x}", digest.finalize()))
}

pub(crate) fn stamp_path(state: &Path, keeper: bool) -> PathBuf {
    state.join(if keeper {
        "release-keeper-built-tree"
    } else {
        "release-built-tree"
    })
}

pub(crate) fn state_path(home: &Path) -> PathBuf {
    env::var_os("XDG_STATE_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local/state"))
        .join("plangraph")
}

type Planner = fn(&serde_json::Value, bool) -> Result<Vec<plan::Binary>, String>;

/// The binaries to install and the cargo arguments that build them, checked against the workspace
/// marks. `planner` is the generator under check; the check does not trust it.
fn prepare(
    metadata: &serde_json::Value,
    keeper: bool,
    planner: Planner,
) -> Result<(Vec<plan::Binary>, Vec<String>), String> {
    let binaries = planner(metadata, keeper)?;
    let args = plan::build_args(&binaries);
    plan::check_build(metadata, &args, keeper)?;
    Ok((binaries, args))
}

pub(crate) fn artifacts_dir(repo: &Path) -> io::Result<PathBuf> {
    Ok(explicit_target(repo)?.join("release"))
}

fn explicit_target(repo: &Path) -> io::Result<PathBuf> {
    let target = env::var_os("CARGO_TARGET_DIR")
        .filter(|value| !value.is_empty())
        .ok_or_else(|| io::Error::other("CARGO_TARGET_DIR must name the shared target"))?;
    Ok(repo.join("rust").join(target))
}

pub(crate) fn binary_dir(home: &Path) -> PathBuf {
    home.join(".local/bin")
}

fn install(repo: &Path, home: &Path, keeper: bool) -> io::Result<()> {
    install_with(repo, home, keeper, plan::plan, |_| Ok(()))
}

fn release_inputs_clean(repo: &Path) -> io::Result<bool> {
    git(
        repo,
        &[
            "status",
            "--porcelain",
            "--",
            "rust",
            MANIFEST_PATH,
            EXCEPTIONS_PATH,
        ],
    )
    .map(|status| status.is_empty())
}

/// Install a planned release, exposing its exact binary names before any publication.
fn install_with(
    repo: &Path,
    home: &Path,
    keeper: bool,
    planner: Planner,
    before_install: impl FnOnce(Vec<String>) -> io::Result<()>,
) -> io::Result<()> {
    let repo = repo.canonicalize()?;
    let bin = binary_dir(home);
    let state = state_path(home);
    fs::create_dir_all(&state)?;
    let _lock = pg_worker_core::lockfile::try_lock(&state.join("release-install.lock"))
        .map_err(io::Error::other)?
        .ok_or_else(|| io::Error::other("another host release install is running"))?;
    let stamp = stamp_path(&state, keeper);
    let release = ReleaseStamp::from_repo(&repo)?;
    let tree = &release.rust_tree;
    let cargo = super::resolve_on_path("cargo", env::var_os("PATH").as_deref())
        .unwrap_or_else(|| home.join(".cargo/bin").join(executable("cargo")));
    let metadata = plan::workspace_metadata(&repo, &cargo)?;
    let (binaries, build_args) = prepare(&metadata, keeper, planner).map_err(io::Error::other)?;
    before_install(binaries.iter().map(|(_, name)| executable(name)).collect())?;
    let reusable = fs::read_to_string(&stamp)
        .ok()
        .filter(|saved| saved.trim() == tree)
        .and_then(|_| ReleaseReceipt::load(&stamp, &release).ok())
        .filter(|receipt| {
            receipt.binaries.len() == binaries.len()
                && binaries
                    .iter()
                    .all(|(_, name)| receipt.binaries.contains_key(&executable(name)))
                && verify_installed(&bin, receipt).is_ok()
        });
    if let Some(mut receipt) = reusable {
        if ReleaseStamp::from_repo(&repo)? != release {
            return Err(io::Error::other(
                "checkout changed during release verification",
            ));
        }
        projections::refresh(&repo, home)?;
        if receipt.activated_head() != release.head {
            if ReleaseStamp::from_repo(&repo)? != release {
                return Err(io::Error::other(
                    "checkout changed during release activation",
                ));
            }
            receipt.activated_head = Some(release.head.clone());
            receipt.save(&stamp)?;
        }
        println!("SAME release {tree}");
        return Ok(());
    }
    if !release_inputs_clean(&repo)? {
        return Err(io::Error::other(
            "checkout has local changes to release inputs",
        ));
    }
    let pin = pg_worker_core::cargo_build_target::resolve_child()?;
    let explicit = explicit_target(&repo)?;
    let expected = absolute_target(&pin.primary)?;
    let explicit = absolute_target(&explicit)?;
    let target = pg_worker_core::cargo_cache::require_writer_target(
        &repo,
        Some(explicit.as_os_str()),
        &expected,
    )?;
    #[cfg(target_os = "linux")]
    let _lease = pg_worker_core::cargo_cache::build_writer_lease(&pin, &target)?;
    let artifacts = target.join("release");
    let mut build = Command::new(cargo);
    build
        .current_dir(repo.join("rust"))
        .args(&build_args)
        .env("CARGO_TARGET_DIR", &target)
        .env("CARGO_BUILD_BUILD_DIR", &target);
    pin.revalidate()?;
    let status = build.status()?;
    if !status.success() {
        return Err(io::Error::other(format!("release build: {status}")));
    }
    if ReleaseStamp::from_repo(&repo)? != release || !release_inputs_clean(&repo)? {
        return Err(io::Error::other(
            "checkout release inputs changed during release build",
        ));
    }
    for (_, name) in &binaries {
        let path = artifacts.join(executable(name));
        if !is_executable(&path) {
            return Err(io::Error::other(format!(
                "missing build artifact {}",
                path.display()
            )));
        }
    }
    fs::create_dir_all(&bin)?;
    let mut installed = Vec::new();
    let mut digests = BTreeMap::new();
    for (_, name) in &binaries {
        let path = executable(name);
        let out = bin.join(&path);
        let digest = publish(&artifacts.join(&path), &out)?;
        digests.insert(
            path,
            ArtifactRecord {
                sha256: digest,
                release_stamp: release.digest.clone(),
            },
        );
        println!("RELEASE INSTALLED {}", out.display());
        installed.push(name.clone());
    }
    // No stamp without every marked binary installed, so the next run tries again.
    plan::check_installed(&metadata, &installed, keeper).map_err(io::Error::other)?;
    projections::refresh(&repo, home)?;
    if ReleaseStamp::from_repo(&repo)? != release || !release_inputs_clean(&repo)? {
        return Err(io::Error::other(
            "checkout release inputs changed during publication",
        ));
    }
    let receipt = ReleaseReceipt {
        schema: 2,
        build_head: release.head.clone(),
        activated_head: Some(release.head.clone()),
        rust_tree: tree.clone(),
        binaries: digests,
    };
    receipt.save(&stamp)?;
    let mut staged = tempfile::NamedTempFile::new_in(&state)?;
    writeln!(staged, "{tree}")?;
    staged.as_file().sync_all()?;
    staged.persist(stamp).map_err(|err| err.error)?;
    Ok(())
}

fn absolute_target(path: &Path) -> io::Result<PathBuf> {
    let mut target = PathBuf::new();
    for part in path.components() {
        if part == std::path::Component::ParentDir {
            target.pop();
        } else {
            target.push(part);
            if target.is_absolute() && target.try_exists()? {
                target = target.canonicalize()?;
            }
        }
    }
    Ok(target)
}

pub(crate) fn executable(name: &str) -> String {
    format!("{name}{}", env::consts::EXE_SUFFIX)
}

pub(super) fn run(args: &[OsString]) -> i32 {
    let (repo, keeper) = match args {
        [repo] => (repo, false),
        [repo, flag] if flag == "--with-keeper-backup" => (repo, true),
        _ => {
            eprintln!("usage: host-sync --install-release REPO [--with-keeper-backup]");
            return 2;
        }
    };
    let home = Env::from_process().home;
    let result = home
        .clone()
        .ok_or_else(|| io::Error::other("HOME is not set"))
        .and_then(|home| install(Path::new(repo), &home, keeper));
    match result {
        Ok(()) => {
            // Informational: unmanaged site executables show up in every host-sync log; the
            // failing gate is `plangraph doctor site`.
            if let Some(home) = home {
                // The host's Rust build settings come with every release: a fresh host has them
                // after its first sync, an existing host keeps the keys it set itself.
                let (code, rows) = crate::setup::run_selected(
                    &home,
                    crate::setup::MANIFEST,
                    crate::setup::Mode::Apply,
                    Some("rust-build"),
                );
                for row in rows {
                    println!("rust-build setup: {row}");
                }
                if code != 0 {
                    eprintln!("WARN rust-build setup failed (exit {code})");
                }
                println!("{}", crate::site::check::host_sync_line(&home));
            }
            0
        }
        Err(error) => {
            eprintln!("FAIL release install: {error}");
            1
        }
    }
}

fn verify_installed(bin: &Path, receipt: &ReleaseReceipt) -> io::Result<()> {
    for (name, artifact) in &receipt.binaries {
        let path = bin.join(name);
        if !fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_file())
            || !is_executable(&path)
            || sha256_file(&path).map_err(io::Error::other)? != artifact.sha256
        {
            return Err(io::Error::other(format!(
                "installed binary differs: {name}"
            )));
        }
    }
    Ok(())
}

fn readback(
    repo: &Path,
    expected: &str,
    home: &Path,
    keeper: bool,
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
    if git(repo, &["rev-parse", "HEAD"])? != *head {
        return Err(io::Error::other(
            "checkout HEAD moved during release readback",
        ));
    }
    Ok(serde_json::json!({
        "status": "current",
        "schema": 1,
        "head": head,
        "build_head": receipt.build_head,
        "activated_head": receipt.activated_head(),
        "rust_tree": tree,
        "installed_at_ms": restart_plan::modified_ms(&stamp_file)?,
        "binaries": receipt.binaries.into_iter().map(|(name, artifact)| (name, artifact.sha256)).collect::<BTreeMap<_, _>>(),
    }))
}

pub(super) fn check(args: &[OsString]) -> i32 {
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
    let result = Env::from_process()
        .home
        .zip(head.to_str())
        .ok_or_else(|| io::Error::other("HOME and a full checkout commit ID are required"))
        .and_then(|(home, head)| {
            let repo = Path::new(repo);
            if head == "--current" {
                current_readback(repo, &home, keeper)
            } else {
                readback(repo, head, &home, keeper)
            }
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
fn current_readback(repo: &Path, home: &Path, keeper: bool) -> io::Result<serde_json::Value> {
    let head = git(repo, &["rev-parse", "HEAD"])?;
    readback(repo, &head, home, keeper).or_else(|error| {
        if keeper {
            Err(error)
        } else {
            readback(repo, &head, home, true)
        }
    })
}

#[cfg(test)]
#[path = "host_sync_release/tests.rs"]
mod tests;
