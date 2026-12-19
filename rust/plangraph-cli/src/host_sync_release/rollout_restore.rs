//! Durable restore set for a host release cycle.
use super::{git, health_checks::command, recovery_receipt, stamp_path, state_path, Config};
use crate::atomic;
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsStr,
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};

#[derive(Deserialize, Serialize)]
struct FileBackup {
    target: PathBuf,
    copy: Option<PathBuf>,
}

#[derive(Default, Deserialize, Serialize)]
enum Completion {
    #[default]
    Legacy,
    Manual,
    Rollout(PathBuf),
}

#[derive(Deserialize, Serialize)]
pub(in crate::host_sync::release) struct Snapshot {
    path: PathBuf,
    repo: PathBuf,
    base: String,
    sha: String,
    files: Vec<FileBackup>,
    reload: bool,
    #[serde(default)]
    restore_process_reader: bool,
    #[serde(default)]
    restore_profile: bool,
    #[serde(default)]
    completion: Completion,
}

impl Snapshot {
    /// Record the checkout and all files that can change before advancing main.
    pub(super) fn start(
        path: &Path,
        config: &Config,
        home: &Path,
        base: &str,
        sha: &str,
        receipt: &Path,
    ) -> Result<Self, String> {
        Self::start_release(
            path,
            &config.repo,
            home,
            config.with_keeper_backup,
            base,
            sha,
            Some((&config.units, receipt)),
        )
    }

    /// Capture the release stamp and any units the activation will change.
    pub(in crate::host_sync::release) fn start_release(
        path: &Path,
        repo: &Path,
        home: &Path,
        keeper: bool,
        base: &str,
        sha: &str,
        rollout: Option<(&[String], &Path)>,
    ) -> Result<Self, String> {
        let (units, completion) = rollout
            .map_or((&[][..], Completion::Manual), |(units, receipt)| {
                (units, Completion::Rollout(receipt.into()))
            });
        #[cfg(target_os = "linux")]
        let restore_process_reader = super::super::readback(repo, base, home, keeper, true)
            .is_ok_and(|receipt| receipt["process_reader_current"] == true);
        #[cfg(not(target_os = "linux"))]
        let restore_process_reader = false;
        let mut snapshot = Self {
            path: path.into(),
            repo: repo.canonicalize().map_err(|e| e.to_string())?,
            base: base.into(),
            sha: sha.into(),
            files: Vec::new(),
            reload: !units.is_empty(),
            restore_profile: false,
            completion,
            restore_process_reader,
        };
        let dir = snapshot.directory();
        if dir.exists() {
            fs::remove_dir_all(&dir).map_err(|e| e.to_string())?;
        }
        fs::create_dir(&dir).map_err(|e| e.to_string())?;
        let state = state_path(home);
        let stamp = stamp_path(&state, keeper);
        let installed_units = unit_dir(home);
        let paths = [stamp.clone(), stamp.with_extension("json")]
            .into_iter()
            .chain(units.iter().map(|name| installed_units.join(name)));
        for path in paths {
            snapshot.capture(path)?;
        }
        snapshot.save()?;
        Ok(snapshot)
    }

    /// Read the interrupted transaction, binding it to this private journal path.
    pub(in crate::host_sync::release) fn load(path: &Path) -> Result<Option<Self>, String> {
        atomic::regular(path).map_err(|e| e.to_string())?;
        let file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.to_string()),
        };
        let snapshot: Self = serde_json::from_reader(file).map_err(|e| e.to_string())?;
        if snapshot.path != path
            || !super::super::object_id(&snapshot.sha)
            || !super::super::object_id(&snapshot.base)
        {
            return Err("invalid host rollout restore journal".into());
        }
        Ok(Some(snapshot))
    }

    /// The release revision described by this transaction.
    pub(super) fn sha(&self) -> &str {
        &self.sha
    }

    /// Check the operation's publication record before deciding whether to restore its files.
    pub(in crate::host_sync::release) fn published(
        &self,
        repo: &Path,
        legacy: impl FnOnce(&str) -> bool,
    ) -> Result<bool, String> {
        self.verify_checkout(repo)?;
        Ok(match &self.completion {
            Completion::Legacy => legacy(&self.sha),
            Completion::Manual => false,
            Completion::Rollout(path) => recovery_receipt(path, &self.sha),
        })
    }

    /// Bind recovery to the checkout captured by the journal.
    fn verify_checkout(&self, repo: &Path) -> Result<(), String> {
        if repo.canonicalize().map_err(|e| e.to_string())? != self.repo {
            return Err("restore journal belongs to a different checkout".into());
        }
        Ok(())
    }

    /// Capture every binary the candidate installer can create or replace.
    pub(in crate::host_sync::release) fn capture_binaries(
        &mut self,
        bin: &Path,
        names: &[String],
    ) -> Result<(), String> {
        let mut paths = Vec::new();
        for name in names {
            if Path::new(name).file_name() != Some(OsStr::new(name)) {
                return Err("invalid candidate binary name".into());
            }
            paths.push(bin.join(name));
        }
        self.capture_paths(&paths)
    }

    /// Save the original files before publishing any candidate executable.
    pub(in crate::host_sync::release) fn capture_paths(
        &mut self,
        paths: &[PathBuf],
    ) -> Result<(), String> {
        for path in paths {
            if !self.files.iter().any(|backup| backup.target == *path) {
                self.capture(path.clone())?;
            }
        }
        self.save()
    }

    /// Mark a profile projection before writing files or restarting workers.
    pub(in crate::host_sync::release) fn capture_profile(
        &mut self,
        paths: &[PathBuf],
    ) -> Result<(), String> {
        self.restore_profile = true;
        self.capture_paths(paths)
    }

    /// Publish tracked unit files through same-directory replacement.
    pub(super) fn install_units(&self, config: &Config, home: &Path) -> Result<(), String> {
        if config.units.is_empty() {
            return Ok(());
        }
        let target = unit_dir(home);
        fs::create_dir_all(&target).map_err(|e| e.to_string())?;
        for name in &config.units {
            let from = self.repo.join("deploy/systemd").join(name);
            let mode = fs::symlink_metadata(&from).map_err(|e| e.to_string())?;
            if !mode.is_file() || mode.file_type().is_symlink() {
                return Err(format!("{name}: candidate unit is not a regular file"));
            }
            replace(&from, &target.join(name))?;
        }
        reload(&self.repo)
    }

    /// Roll the pinned checkout and each captured file back, keeping the journal on any failure.
    pub(super) fn restore(&self, config: &Config, home: &Path) -> Result<(), String> {
        self.restore_release(&config.repo, home)
    }

    /// Roll back the checkout, published files and projections from one activation attempt.
    pub(in crate::host_sync::release) fn restore_release(
        &self,
        repo: &Path,
        home: &Path,
    ) -> Result<(), String> {
        self.restore_with(
            repo,
            home,
            crate::host_sync::host_profile::restore_projection,
        )
    }

    /// Restore the captured files before refreshing any active unit environment.
    fn restore_with(
        &self,
        repo: &Path,
        home: &Path,
        restore_profile: impl FnOnce() -> io::Result<()>,
    ) -> Result<(), String> {
        self.verify_checkout(repo)?;
        let current = git(&self.repo, &["rev-parse", "HEAD"]).map_err(|e| e.to_string())?;
        if current == self.sha {
            git(&self.repo, &["reset", "--keep", &self.base]).map_err(|e| e.to_string())?;
        } else if current != self.base {
            return Err("checkout moved outside the host rollout transaction".into());
        }
        for backup in &self.files {
            if let Some(copy) = &backup.copy {
                replace(copy, &backup.target)?;
            } else {
                remove(&backup.target)?;
            }
        }
        #[cfg(target_os = "linux")]
        if self.restore_process_reader {
            super::super::process_reader::promote(&self.repo, home)
                .map_err(|error| error.to_string())?;
        }
        if self.restore_profile {
            restore_profile().map_err(|error| error.to_string())?;
        } else if self.reload {
            reload(&self.repo)?;
        }
        super::super::projections::refresh(home).map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Remove the journal before removing the copies it references.
    pub(in crate::host_sync::release) fn finish(&self) -> Result<(), String> {
        remove(&self.path)?;
        match fs::remove_dir_all(self.directory()) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.to_string()),
        }
    }

    /// Private backup directory adjacent to the transaction record.
    fn directory(&self) -> PathBuf {
        self.path.with_extension("files")
    }

    /// Capture a file or its absence, without following a symlink.
    fn capture(&mut self, target: PathBuf) -> Result<(), String> {
        atomic::regular(&target).map_err(|e| format!("{}: {e}", target.display()))?;
        let backup = self.directory().join(self.files.len().to_string());
        let copy = match atomic::copy(&target, &backup) {
            Ok(()) => Some(backup),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.to_string()),
        };
        self.files.push(FileBackup { target, copy });
        Ok(())
    }

    /// Persist the complete restore record before replacing its target files.
    fn save(&self) -> Result<(), String> {
        let json = serde_json::to_vec(self).map_err(|e| e.to_string())?;
        atomic::write(&self.path, &json).map_err(|e| e.to_string())
    }
}

/// Resolve the user service directory under the same XDG root systemd reads.
pub(super) fn unit_dir(home: &Path) -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|path| !path.is_empty())
        .map_or_else(|| home.join(".config"), PathBuf::from)
        .join("systemd/user")
}

/// Copy bytes and mode into a same-directory staging file, then replace the name.
fn replace(from: &Path, to: &Path) -> Result<(), String> {
    atomic::copy(from, to).map_err(|e| e.to_string())
}

/// Remove a file when present.
fn remove(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.to_string()),
    }
}

/// Reload unit definitions without restarting a user service.
fn reload(repo: &Path) -> Result<(), String> {
    command(repo, OsStr::new("systemctl"), &["--user", "daemon-reload"]).map(|_| ())
}

/// An interrupted activation restores the old environment before reloading active units.
#[test]
fn profile_rollback_restores_generated_files_before_restarting_units() {
    use crate::host_sync::host_profile::projection_paths;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let run = |args: &[&str]| {
        let out = pg_worker_core::git_test_support::command(root)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    };
    run(&["init", "-q"]);
    run(&["commit", "--allow-empty", "-qm", "before"]);
    let before = git(root, &["rev-parse", "HEAD"]).unwrap();
    run(&["commit", "--allow-empty", "-qm", "after"]);
    let after = git(root, &["rev-parse", "HEAD"]).unwrap();
    let journal = root.join("journal.json");
    let paths = projection_paths(root);
    let previous = &paths[0];
    fs::create_dir_all(previous.parent().unwrap()).unwrap();
    fs::write(previous, "old").unwrap();
    let mut snapshot =
        Snapshot::start_release(&journal, root, root, false, &before, &after, None).unwrap();
    snapshot.capture_profile(&paths).unwrap();
    for path in &paths {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "new").unwrap();
    }
    let restored = Snapshot::load(&journal).unwrap().unwrap();
    let checked = std::cell::Cell::new(false);
    restored
        .restore_with(root, root, || {
            checked.set(true);
            assert_eq!(fs::read_to_string(previous).unwrap(), "old");
            assert!(paths.iter().skip(1).all(|path| !path.exists()));
            assert_eq!(git(root, &["rev-parse", "HEAD"]).unwrap(), before);
            Ok(())
        })
        .unwrap();
    assert!(checked.get());
}
