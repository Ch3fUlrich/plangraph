//! Durable restore set for a host release cycle.
use super::{git, health_checks::command, stamp_path, state_path, Config};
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

#[derive(Deserialize, Serialize)]
pub(super) struct Snapshot {
    path: PathBuf,
    repo: PathBuf,
    base: String,
    sha: String,
    files: Vec<FileBackup>,
    reload: bool,
}

impl Snapshot {
    /// Record the checkout and all files that can change before advancing main.
    pub(super) fn start(
        path: &Path,
        config: &Config,
        home: &Path,
        base: &str,
        sha: &str,
    ) -> Result<Self, String> {
        let mut snapshot = Self {
            path: path.into(),
            repo: config.repo.canonicalize().map_err(|e| e.to_string())?,
            base: base.into(),
            sha: sha.into(),
            files: Vec::new(),
            reload: !config.units.is_empty(),
        };
        let dir = snapshot.directory();
        if dir.exists() {
            fs::remove_dir_all(&dir).map_err(|e| e.to_string())?;
        }
        fs::create_dir(&dir).map_err(|e| e.to_string())?;
        let state = state_path(home);
        let stamp = stamp_path(&state, config.with_keeper_backup);
        let units = unit_dir(home);
        let paths = [stamp.clone(), stamp.with_extension("json")]
            .into_iter()
            .chain(config.units.iter().map(|name| units.join(name)));
        for path in paths {
            snapshot.capture(path)?;
        }
        snapshot.save()?;
        Ok(snapshot)
    }

    /// Read the interrupted transaction, binding it to this private journal path.
    pub(super) fn load(path: &Path) -> Result<Option<Self>, String> {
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

    /// Capture every binary the candidate installer can create or replace.
    pub(super) fn capture_binaries(&mut self, bin: &Path, names: &[String]) -> Result<(), String> {
        for name in names {
            if Path::new(name).file_name() != Some(OsStr::new(name)) {
                return Err("invalid candidate binary name".into());
            }
            self.capture(bin.join(name))?;
        }
        self.save()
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
        if config.repo.canonicalize().map_err(|e| e.to_string())? != self.repo {
            return Err("restore journal belongs to a different checkout".into());
        }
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
        if self.reload {
            reload(&self.repo)?;
        }
        super::super::projections::refresh(&self.repo, home).map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Remove the journal before removing the copies it references.
    pub(super) fn finish(&self) -> Result<(), String> {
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
