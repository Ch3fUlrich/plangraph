//! A built train's part order, passed to the installed Git pre-push hook.
use super::git;
use super::train::Manifest;
use pg_worker_core::run::record_io::atomic_write_private;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

const TRAIN_PREFIX: &str = "land/train-";

pub(super) fn is_train_branch(branch: &str) -> bool {
    branch
        .strip_prefix(TRAIN_PREFIX)
        .is_some_and(|name| !name.is_empty())
}

pub(super) fn manifest_path(repo: &Path, branch: &str) -> Result<PathBuf, String> {
    if !is_train_branch(branch) {
        return Err("train push requires a land/train-* branch".into());
    }
    git::out(repo, &["check-ref-format", &format!("refs/heads/{branch}")])?;
    let common = git::out(
        repo,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    Ok(PathBuf::from(common)
        .join("plangraph/train-manifests")
        .join(format!("{branch}.heads")))
}

pub(super) fn write_manifest(repo: &Path, branch: &str, manifest: &Manifest) -> Result<(), String> {
    write_order(repo, branch, manifest, false)
}

/// Save the order of a fresh combined train without overwriting somebody else's manifest.
pub(super) fn write_new_manifest(
    repo: &Path,
    branch: &str,
    manifest: &Manifest,
) -> Result<(), String> {
    write_order(repo, branch, manifest, true)
}

/// Persist the part head order that the shared push check consumes.
fn write_order(repo: &Path, branch: &str, manifest: &Manifest, new: bool) -> Result<(), String> {
    let path = manifest_path(repo, branch)?;
    let mut heads = String::new();
    for part in &manifest.parts {
        heads.push_str(part.merge_head());
        heads.push('\n');
    }
    let create = || -> std::io::Result<()> {
        let dir = path
            .parent()
            .ok_or_else(|| std::io::Error::other("manifest has no parent"))?;
        std::fs::create_dir_all(dir)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        file.write_all(heads.as_bytes())?;
        file.persist_noclobber(&path)?;
        Ok(())
    };
    if new {
        create()
    } else {
        atomic_write_private(&path, heads.as_bytes())
    }
    .map_err(|e| format!("cannot save push manifest for {branch}: {e}"))?;
    super::delivery::record(repo, manifest)
}

pub(super) fn run(repo: &Path, branch: &str) -> Result<(), String> {
    let manifest = manifest_path(repo, branch)?;
    if !manifest.is_file() {
        return Err(format!(
            "train push manifest missing for {branch}; build the train first"
        ));
    }
    let reference = format!("refs/heads/{branch}");
    let head = git::out(repo, &["rev-parse", "--verify", &reference])?;
    if repo.join("tools/ci_select.py").is_file()
        || git::out(repo, &["cat-file", "-t", "origin/main:tools/ci_select.py"]).is_ok()
    {
        pg_worker_core::fast_check_stamp::landing_gate::require_green(repo, &head)?;
    }
    let local_env = git::out(repo, &["rev-parse", "--local-env-vars"])?;
    // Keep credentials and hook configuration, but keep the push in the chosen checkout.
    let mut command = Command::new("git");
    command.current_dir(repo);
    for variable in local_env.lines() {
        command.env_remove(variable);
    }
    let status = command
        .env("PLANGRAPH_TRAIN_MANIFEST", manifest)
        .env("PREFLIGHT_FAST", "1")
        .args([
            "push",
            "--no-follow-tags",
            "origin",
            &format!("{head}:{reference}"),
        ])
        .status()
        .map_err(|e| format!("train push failed: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("train push failed: {status}"))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::super::build::{build, publish};
    use super::super::build_tests::{g, part, Fx};
    use super::super::cli;

    #[test]
    fn train_push_uses_the_built_manifest_and_runs_the_hook() {
        let fx = Fx::new();
        let base = fx.base();
        let head = fx.commit(&base, "part.txt", "part\n");
        let manifest = build(&fx.input(vec![part(1, &head, None)], "", None))
            .unwrap()
            .manifest
            .unwrap();
        let branch = "land/train-fixture";
        publish(fx.path(), branch, &manifest).unwrap();

        let remote = tempfile::tempdir().unwrap();
        g(remote.path(), &["init", "-q", "--bare"]);
        g(
            fx.path(),
            &["remote", "add", "origin", remote.path().to_str().unwrap()],
        );

        let hook = fx.path().join(".git/hooks/pre-push");
        let script = format!(
            "#!/bin/sh\n\
             test \"$PREFLIGHT_FAST\" = 1 || exit 1\n\
             test \"$(cat \"$PLANGRAPH_TRAIN_MANIFEST\")\" = {head} || exit 1\n\
             touch .git/hook-ran\n"
        );
        pg_worker_core::executable_test_support::write_private_executable(&hook, script);
        let args = [
            "push",
            "--repo",
            fx.path().to_str().unwrap(),
            "--branch",
            branch,
        ]
        .map(str::to_owned);
        assert_eq!(cli::run(fx.path(), &args), 0);
        assert!(fx.path().join(".git/hook-ran").is_file());
        assert_eq!(g(remote.path(), &["rev-parse", branch]), manifest.train_sha);
    }
}
