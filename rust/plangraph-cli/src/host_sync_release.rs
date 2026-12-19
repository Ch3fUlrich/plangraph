//! Build and publish the host tooling from the synchronized Rust tree.
use super::{is_executable, plan, Env};
use crate::deploy_manifest::stamp::{
    object_id, sha256_file, ReleaseReceipt, ReleaseStamp, EXCEPTIONS_PATH,
};
use crate::deploy_manifest::MANIFEST_PATH;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::{env, fs};

const ARTIFACT_RECEIPT_ENV: &str = "PLANGRAPH_RELEASE_ARTIFACT_RECEIPT";

#[path = "host_sync_release/build.rs"]
mod build;
#[path = "host_sync_release/claude_hooks.rs"]
mod claude_hooks;
#[path = "host_sync_release/fleet.rs"]
pub(super) mod fleet;
#[cfg(target_os = "linux")]
#[path = "host_sync_release/process_reader.rs"]
pub(super) mod process_reader;
#[path = "host_sync_release/projections.rs"]
mod projections;
#[path = "host_sync_release/publication.rs"]
mod publication;
use publication::{publish_release, InstallHost};
#[path = "host_sync_release/readback.rs"]
mod readback;
use build::{publish, target as build_target};
pub(super) use readback::check;
#[cfg(target_os = "linux")]
use readback::current_readback;
use readback::readback;
#[path = "host_sync_release/rollout_artifacts.rs"]
mod rollout_artifacts;
use rollout_artifacts::BuildRelease;
#[path = "host_sync_release/refresh_main.rs"]
pub(super) mod refresh_main;
#[path = "host_sync_release/restart_plan.rs"]
mod restart_plan;
#[path = "host_sync_release/rollout.rs"]
pub(super) mod rollout;
pub(super) use restart_plan::{apply_run as apply_restart, run as plan_restart};

pub(crate) use super::plan::cargo_path;
pub(super) use crate::deploy_manifest::stamp::git;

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

/// Build or reuse a local release with the ordinary host installer.
fn install(repo: &Path, home: &Path, keeper: bool) -> io::Result<()> {
    let env = Env::from_process();
    let host = InstallHost::local(home, env.host_name.as_deref().unwrap_or("local"));
    install_with(repo, &host, keeper, plan::plan, None, |_| Ok(()))?;
    super::host_profile::observe_local_release(repo, home, |_| Ok(()))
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
    host: &InstallHost<'_>,
    keeper: bool,
    planner: Planner,
    source: Option<&BuildRelease<'_>>,
    before_install: impl FnOnce(Vec<String>) -> io::Result<()>,
) -> io::Result<()> {
    let repo = repo.canonicalize()?;
    let home = host.home;
    let bin = binary_dir(home);
    let state = state_path(home);
    fs::create_dir_all(&state)?;
    let _lock = pg_worker_core::lockfile::try_lock(&state.join("release-install.lock"))
        .map_err(io::Error::other)?
        .ok_or_else(|| io::Error::other("another host release install is running"))?;
    let stamp = stamp_path(&state, keeper);
    let release = ReleaseStamp::from_repo(&repo)?;
    let tree = &release.rust_tree;
    if let Some(source) = source {
        source.receipt.verify(&release)?;
        if source.receipt.activated_head() != release.head || !release_inputs_clean(&repo)? {
            return Err(io::Error::other(
                "checkout differs from the build host release",
            ));
        }
        let names: Vec<_> = source.receipt.binaries.keys().cloned().collect();
        before_install(names.clone())?;
        return publish_release(
            &repo,
            host,
            &stamp,
            &release,
            source.bin,
            &names,
            Some(&source.receipt),
        );
    }
    let cargo = cargo_path(home, env::var_os("PATH").as_deref());
    let metadata = plan::workspace_metadata(&repo, &cargo)?;
    let (binaries, build_args) = prepare(&metadata, keeper, planner).map_err(io::Error::other)?;
    let names: Vec<_> = binaries.iter().map(|(_, name)| executable(name)).collect();
    before_install(names.clone())?;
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
        projections::refresh(home)?;
        if receipt.activated_head() != release.head {
            if ReleaseStamp::from_repo(&repo)? != release {
                return Err(io::Error::other(
                    "checkout changed during release activation",
                ));
            }
            receipt.activated_head = Some(release.head.clone());
            receipt.save(&stamp)?;
        }
        host.refresh_reader(&repo, &receipt)?;
        println!("SAME release {tree}");
        return Ok(());
    }
    if !release_inputs_clean(&repo)? {
        return Err(io::Error::other(
            "checkout has local changes to release inputs",
        ));
    }
    build::with_artifacts(&repo, &repo, &cargo, &build_args, |artifacts| {
        if ReleaseStamp::from_repo(&repo)? != release || !release_inputs_clean(&repo)? {
            return Err(io::Error::other(
                "checkout release inputs changed during release build",
            ));
        }
        build::verify_artifacts(artifacts, &binaries)?;
        let installed: Vec<_> = binaries.iter().map(|(_, name)| name.clone()).collect();
        plan::check_installed(&metadata, &installed, keeper).map_err(io::Error::other)?;
        publish_release(&repo, host, &stamp, &release, artifacts, &names, None)
    })
}

pub(crate) fn executable(name: &str) -> String {
    format!("{name}{}", env::consts::EXE_SUFFIX)
}

/// Install a release for the current host and report its outcome to the CLI.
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
        .as_deref()
        .ok_or_else(|| io::Error::other("HOME is not set"))
        .and_then(|home| {
            let repo = Path::new(repo);
            let head = git(repo, &["rev-parse", "HEAD"])?;
            claude_hooks::install(repo, &head, home, None, |_| Ok(()))?;
            install(repo, home, keeper)
        });
    match result {
        Ok(()) => {
            // Informational: unmanaged site executables show up in every host-sync log; the
            // failing gate is `plangraph doctor site`.
            if let Some(home) = home {
                println!(
                    "{}",
                    super::muse_check(env::var_os("PATH").as_deref(), Some(&home))
                );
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

/// Keep artifact identity evidence distinct from a live protocol check.
fn reader_readback(
    check_reader: bool,
    check: impl FnOnce(bool) -> io::Result<Option<bool>>,
) -> io::Result<(Option<bool>, Option<bool>)> {
    if check_reader {
        check(true).map(|current| (current, None))
    } else {
        Ok((None, check(false).ok().flatten()))
    }
}

#[cfg(test)]
#[path = "host_sync_release/tests.rs"]
mod tests;
