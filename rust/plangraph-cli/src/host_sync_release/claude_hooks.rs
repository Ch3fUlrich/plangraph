//! Install the hooks of the pinned candidate while the previous checkout is still active.
use super::{
    build, cargo_path, executable, git, is_executable, plan, BuildRelease, ReleaseReceipt,
};
use crate::deploy_manifest::{claude_hooks::SETTINGS_PATH, Manifest, MANIFEST_PATH};
use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs, io,
    path::{Path, PathBuf},
};

/// Read the settings and manifest from the same Git revision and resolve their install paths.
fn required(repo: &Path, head: &str, home: &Path) -> io::Result<BTreeMap<PathBuf, plan::Binary>> {
    if git(repo, &["ls-tree", "--name-only", head, "--", SETTINGS_PATH])?.is_empty() {
        return Ok(BTreeMap::new());
    }
    let settings = git(repo, &["show", &format!("{head}:{SETTINGS_PATH}")])?;
    let manifest = git(repo, &["show", &format!("{head}:{MANIFEST_PATH}")])?;
    Manifest::parse(&manifest)
        .and_then(|manifest| {
            Ok(manifest
                .claude_hook_binaries(&settings)?
                .into_iter()
                .map(|(path, (package, name))| {
                    let path = path
                        .strip_prefix("~/")
                        .map_or_else(|| PathBuf::from(&path), |relative| home.join(relative));
                    (path, (package.to_owned(), name.to_owned()))
                })
                .collect())
        })
        .map_err(io::Error::other)
}

/// Check that the active settings can find every executable on this host.
pub(super) fn verify(repo: &Path, head: &str, home: &Path) -> io::Result<()> {
    for path in required(repo, head, home)?.into_keys() {
        if !is_executable(&path) {
            return Err(io::Error::other(format!(
                "missing Claude hook executable {}",
                path.display()
            )));
        }
    }
    Ok(())
}

/// Determine whether the pinned hook set needs a local build during rollout.
pub(super) fn needs_local_build(
    repo: &Path,
    head: &str,
    home: &Path,
    source: &BuildRelease<'_>,
) -> io::Result<bool> {
    Ok(!covers_hooks(&required(repo, head, home)?, &source.receipt))
}

/// A producer can supply the hook set only when its receipt records every artifact.
fn covers_hooks(hooks: &BTreeMap<PathBuf, plan::Binary>, receipt: &ReleaseReceipt) -> bool {
    hooks
        .values()
        .all(|(_, name)| receipt.binaries.contains_key(&executable(name)))
}

/// Install pinned hooks from a complete producer receipt or build them before activation.
pub(super) fn install(
    repo: &Path,
    head: &str,
    home: &Path,
    source: Option<&BuildRelease<'_>>,
    before_publish: impl FnOnce(&[PathBuf]) -> io::Result<()>,
) -> io::Result<()> {
    let repo = repo.canonicalize()?;
    let hooks = required(&repo, head, home)?;
    if hooks.is_empty() {
        return Ok(());
    }
    if let Some(source) = source.filter(|source| covers_hooks(&hooks, &source.receipt)) {
        return publish(&hooks, source.bin, Some(&source.receipt), before_publish);
    }
    let binaries: Vec<_> = hooks
        .values()
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let names: BTreeSet<_> = binaries.iter().map(|(_, name)| name).collect();
    if names.len() != binaries.len() {
        return Err(io::Error::other(
            "Claude hook build has conflicting binary names",
        ));
    }
    let cargo = cargo_path(home, env::var_os("PATH").as_deref());
    let staging = tempfile::tempdir()?;
    let source = staging.path().join("candidate");
    let source_arg = source
        .to_str()
        .ok_or_else(|| io::Error::other("candidate path is not UTF-8"))?;
    git(&repo, &["worktree", "add", "--detach", source_arg, head])?;
    let result = build::with_artifacts(
        &repo,
        &source,
        &cargo,
        &plan::build_args(&binaries),
        |artifacts| {
            build::verify_artifacts(artifacts, &binaries)?;
            publish(&hooks, artifacts, None, before_publish)
        },
    );
    let cleanup = git(&repo, &["worktree", "remove", "--force", source_arg]);
    result.and(cleanup.map(|_| ()))
}

/// Snapshot every destination and check producer digests before replacing executable bytes.
fn publish(
    hooks: &BTreeMap<PathBuf, plan::Binary>,
    artifacts: &Path,
    receipt: Option<&ReleaseReceipt>,
    before_publish: impl FnOnce(&[PathBuf]) -> io::Result<()>,
) -> io::Result<()> {
    let paths: Vec<_> = hooks.keys().cloned().collect();
    for path in &paths {
        crate::atomic::regular(path)?;
    }
    let artifacts = hooks
        .iter()
        .map(|(path, (_, name))| {
            let name = executable(name);
            let expected = receipt
                .map(|receipt| {
                    receipt
                        .binaries
                        .get(&name)
                        .map(|record| record.sha256.as_str())
                        .ok_or_else(|| {
                            io::Error::other(format!("build host receipt has no hook {name}"))
                        })
                })
                .transpose()?;
            Ok((path, artifacts.join(name), expected))
        })
        .collect::<io::Result<Vec<_>>>()?;
    before_publish(&paths)?;
    for (path, source, expected) in artifacts {
        fs::create_dir_all(path.parent().unwrap())?;
        build::publish(&source, path, expected)?;
        println!("RELEASE INSTALLED {}", path.display());
    }
    Ok(())
}
