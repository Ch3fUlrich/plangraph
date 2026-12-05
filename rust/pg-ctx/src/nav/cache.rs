//! The repository-common navigation caches: path-independent syntax artifacts (layer a) and
//! assembled indexes keyed by commit and auxiliary inputs (layer b). Each layer has its own
//! byte cap; publication and eviction hold the root's exclusive lock, index readers hold the
//! shared lock, so a build never evicts an entry that a reader is extracting.
use super::NavResult;
use serde::{de::DeserializeOwned, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, BufWriter, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Byte caps from the disk-hygiene configuration (`deploy/systemd/disk-hygiene.env.example`).
pub const SYNTAX_CAP_ENV: &str = "PG_CTX_SYNTAX_CACHE_BYTES";
pub const INDEX_CAP_ENV: &str = "PG_CTX_INDEX_CACHE_BYTES";
const DEFAULT_SYNTAX_CAP: u64 = 256 << 20;
const DEFAULT_INDEX_CAP: u64 = 1 << 30;
const ENTRY: &str = "json";

#[derive(Clone, Copy)]
pub(super) enum Layer {
    Syntax,
    Index,
}

impl Layer {
    fn dir(self) -> &'static str {
        match self {
            Self::Syntax => "syntax",
            Self::Index => "index",
        }
    }

    pub(super) fn cap(self) -> NavResult<u64> {
        let (name, default) = match self {
            Self::Syntax => (SYNTAX_CAP_ENV, DEFAULT_SYNTAX_CAP),
            Self::Index => (INDEX_CAP_ENV, DEFAULT_INDEX_CAP),
        };
        match std::env::var(name) {
            Ok(value) => value
                .trim()
                .parse()
                .map_err(|_| format!("{name} must be a byte count, got {value:?}").into()),
            Err(_) => Ok(default),
        }
    }
}

pub(super) struct Cache {
    root: PathBuf,
}

/// A held lock on the cache root; dropping it releases the lock.
pub(super) struct Guard(#[allow(dead_code)] File);

impl Cache {
    pub(super) fn open(root: PathBuf) -> NavResult<Self> {
        for layer in [Layer::Syntax, Layer::Index] {
            fs::create_dir_all(root.join(layer.dir()))?;
        }
        Ok(Self { root })
    }

    fn lock_file(&self) -> NavResult<File> {
        Ok(OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.root.join("lock"))?)
    }

    pub(super) fn shared(&self) -> NavResult<Guard> {
        let file = self.lock_file()?;
        file.lock_shared()?;
        Ok(Guard(file))
    }

    pub(super) fn exclusive(&self) -> NavResult<Guard> {
        let file = self.lock_file()?;
        file.lock()?;
        Ok(Guard(file))
    }

    pub(super) fn path(&self, layer: Layer, key: &str) -> NavResult<PathBuf> {
        if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!("invalid navigation cache key {key:?}").into());
        }
        Ok(self.root.join(layer.dir()).join(format!("{key}.{ENTRY}")))
    }

    /// Read an entry and refresh its recency; `None` when absent or evicted meanwhile.
    pub(super) fn read<T: DeserializeOwned>(
        &self,
        layer: Layer,
        key: &str,
    ) -> NavResult<Option<T>> {
        let path = self.path(layer, key)?;
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("{}: {error}", path.display()).into()),
        };
        let value = serde_json::from_reader(BufReader::new(file))
            .map_err(|error| format!("{}: {error}", path.display()))?;
        touch(&path);
        Ok(Some(value))
    }

    /// Write a complete entry atomically. The caller holds the exclusive lock.
    pub(super) fn write(&self, layer: Layer, key: &str, bytes: &[u8]) -> NavResult<PathBuf> {
        let path = self.path(layer, key)?;
        let mut temporary = tempfile::NamedTempFile::new_in(self.root.join(layer.dir()))?;
        temporary.as_file_mut().write_all(bytes)?;
        temporary.as_file_mut().flush()?;
        temporary.persist(&path)?;
        Ok(path)
    }

    /// Evict least recently used entries until the layer fits `cap`; equal recency evicts the
    /// smaller key first. `keep` is never evicted. The caller holds the exclusive lock.
    pub(super) fn evict(&self, layer: Layer, cap: u64, keep: Option<&str>) -> NavResult<()> {
        let mut entries = Vec::new();
        let mut total = 0u64;
        for entry in fs::read_dir(self.root.join(layer.dir()))? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(key) = name.strip_suffix(&format!(".{ENTRY}")) else {
                continue;
            };
            let metadata = match entry.metadata() {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            };
            total += metadata.len();
            let used = metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            entries.push((used, key.to_owned(), metadata.len()));
        }
        entries.sort();
        for (_, key, len) in entries {
            if total <= cap {
                break;
            }
            if Some(key.as_str()) == keep {
                continue;
            }
            match fs::remove_file(self.path(layer, &key)?) {
                Ok(()) => total -= len,
                Err(error) if error.kind() == ErrorKind::NotFound => total -= len,
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }
}

/// Serialize one entry in full before anything is published.
pub(super) fn encode(value: &impl Serialize) -> NavResult<Vec<u8>> {
    let mut bytes = Vec::new();
    {
        let mut writer = BufWriter::new(&mut bytes);
        serde_json::to_writer(&mut writer, value)?;
        writer.flush()?;
    }
    Ok(bytes)
}

fn touch(path: &Path) {
    // Recency is best effort: an entry evicted between read and touch is simply gone.
    if let Ok(file) = OpenOptions::new().write(true).open(path) {
        let _ = file.set_modified(SystemTime::now());
    }
}
