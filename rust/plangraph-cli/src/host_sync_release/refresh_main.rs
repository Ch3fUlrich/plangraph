use super::{
    binary_dir, claude_hooks, git, install_with, plan, readback, rollout, state_path, Env,
    InstallHost,
};
use rollout::restore::Snapshot;
use std::{ffi::OsString, fs, io, path::Path};

const MAIN: &str = "refs/remotes/origin/main";
const REFSPEC: &str = "refs/heads/main:refs/remotes/origin/main";
const FETCH_ATTEMPTS: usize = 3;

/// Read the full tracking commit used by the fetch and final readback.
pub(super) fn main_tip(repo: &Path) -> io::Result<String> {
    git(repo, &["rev-parse", "--verify", MAIN])
}

/// Verify that the checked-out release still covers the current tracking ref.
pub(super) fn verify_current(repo: &Path, expected: &str) -> io::Result<()> {
    let head = git(repo, &["rev-parse", "HEAD"])?;
    if head != expected {
        return Err(io::Error::other(format!(
            "checkout HEAD changed to {} after release readback",
            head.get(..12).unwrap_or(&head)
        )));
    }
    let tip = main_tip(repo)?;
    if tip != expected {
        return Err(io::Error::other(format!(
            "origin/main advanced to {} during activation",
            tip.get(..12).unwrap_or(&tip)
        )));
    }
    Ok(())
}

/// Retry a failed fetch unless a concurrent fetch advanced the exact ref we need.
pub(super) fn fetch_main(repo: &Path) -> io::Result<String> {
    fetch_main_with(|args| git(repo, args))
}

/// Fetch the main tip with the Git client that owns the checkout.
pub(super) fn fetch_main_with(git: impl Fn(&[&str]) -> io::Result<String>) -> io::Result<String> {
    let main_tip = || git(&["rev-parse", "--verify", MAIN]);
    for attempt in 1..=FETCH_ATTEMPTS {
        let before = main_tip().ok();
        match git(&["fetch", "--no-tags", "origin", REFSPEC]) {
            Ok(_) => return main_tip(),
            Err(error) => {
                let detail = error.to_string();
                let lost_lock = detail.lines().any(|line| {
                    line.contains("cannot lock ref")
                        && line.contains(MAIN)
                        && line.contains(" but expected ")
                });
                if lost_lock {
                    let advanced = main_tip()
                        .ok()
                        .filter(|after| before.as_deref() != Some(after.as_str()));
                    if let Some(tip) = advanced {
                        return Ok(tip);
                    }
                }
                if attempt == FETCH_ATTEMPTS {
                    return Err(io::Error::other(format!(
                        "fetch origin/main after {attempt} attempts: {error}"
                    )));
                }
            }
        }
    }
    unreachable!("every last fetch attempt returns its result")
}

/// Activate an exact landed release or restore the checkout and installed files after failure.
fn refresh(
    repo: &Path,
    home: &Path,
    xdg_config: Option<&Path>,
    keeper: bool,
) -> io::Result<(String, String)> {
    if git(repo, &["symbolic-ref", "--quiet", "HEAD"])? != "refs/heads/main" {
        return Err(io::Error::other("host checkout must be on main"));
    }
    let state = state_path(home);
    fs::create_dir_all(&state)?;
    let _lock = crate::atomic::try_lock(&state.join("host-rollout"))?;
    let pending = state.join("rollout-restore.json");
    if let Some(prior) = Snapshot::load(&pending).map_err(io::Error::other)? {
        if !prior
            .published(repo, |sha| {
                rollout::legacy_receipt(repo, home, xdg_config, sha)
            })
            .map_err(io::Error::other)?
        {
            prior
                .restore_release(repo, home)
                .map_err(io::Error::other)?;
        }
        prior.finish().map_err(io::Error::other)?;
    }
    let expected = fetch_main(repo)?;
    let base = git(repo, &["rev-parse", "HEAD"])?;
    git(repo, &["merge-base", "--is-ancestor", &base, &expected])?;
    let mut snapshot =
        Snapshot::start_release(&pending, repo, home, keeper, &base, &expected, None)
            .map_err(io::Error::other)?;
    match activate(repo, home, keeper, &expected, &mut snapshot) {
        Ok(tree) => {
            snapshot.finish().map_err(io::Error::other)?;
            Ok((expected, tree))
        }
        Err(failure) => {
            snapshot
                .restore_release(repo, home)
                .and_then(|()| snapshot.finish())
                .map_err(|restore| {
                    io::Error::other(format!("{failure}; refresh rollback: {restore}"))
                })?;
            Err(failure)
        }
    }
}

/// Capture each destination before the corresponding stage can publish its artifacts.
fn activate(
    repo: &Path,
    home: &Path,
    keeper: bool,
    expected: &str,
    snapshot: &mut Snapshot,
) -> io::Result<String> {
    claude_hooks::install(repo, expected, home, None, |paths| {
        snapshot.capture_paths(paths).map_err(io::Error::other)
    })?;
    git(repo, &["merge", "--ff-only", expected])?;
    if git(repo, &["rev-parse", "HEAD"])? != expected {
        return Err(io::Error::other("checkout main differs from origin/main"));
    }
    let env = Env::from_process();
    let host = InstallHost::local(home, env.host_name.as_deref().unwrap_or("local"));
    install_with(repo, &host, keeper, plan::plan, None, |names| {
        snapshot
            .capture_binaries(&binary_dir(home), &names)
            .map_err(io::Error::other)
    })?;
    super::super::host_profile::observe_local_release(repo, home, |paths| {
        snapshot.capture_profile(paths).map_err(io::Error::other)
    })?;
    let receipt = readback(repo, expected, home, keeper, true)?;
    verify_current(repo, expected)?;
    let tree = receipt["rust_tree"]
        .as_str()
        .ok_or_else(|| io::Error::other("installed release readback is missing its Rust tree"))?;
    Ok(tree.to_owned())
}

/// Run a manual refresh and print one verified checkout/release line.
pub(in crate::host_sync) fn run(args: &[OsString]) -> i32 {
    let (repo, keeper) = match args {
        [repo] => (repo, false),
        [repo, flag] if flag == "--with-keeper-backup" => (repo, true),
        _ => {
            eprintln!("usage: host-sync --refresh-main REPO [--with-keeper-backup]");
            return 2;
        }
    };
    let env = Env::from_process();
    let result = env
        .home
        .as_deref()
        .ok_or_else(|| io::Error::other("HOME is not set"))
        .and_then(|home| {
            refresh(
                Path::new(repo),
                home,
                env.xdg_config_home.as_deref(),
                keeper,
            )
        });
    match result {
        Ok((head, release)) => {
            println!("at {head} installed {release}");
            0
        }
        Err(error) => {
            eprintln!(
                "FAIL refresh main: {}",
                pg_worker_core::redact::redact(&error.to_string())
            );
            1
        }
    }
}
