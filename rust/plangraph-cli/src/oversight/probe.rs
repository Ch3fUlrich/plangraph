use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::time::UNIX_EPOCH;

const FILE_CAP: u64 = 8 * 1024 * 1024;

#[derive(Clone, Debug)]
pub(super) struct Metadata {
    pub id: (u64, u64),
    pub modified: i64,
    pub len: u64,
    pub file: bool,
}

#[derive(Clone, Debug)]
pub(super) struct FileRead {
    pub meta: Metadata,
    pub start: u64,
    pub bytes: Vec<u8>,
}

pub(super) trait Probe: Send + Sync {
    fn file_chunk(
        &self,
        path: &Path,
        expected: Option<(u64, u64)>,
        offset: u64,
    ) -> Result<Option<FileRead>, String>;
}

pub(super) struct SystemProbe;

fn metadata(meta: &fs::Metadata) -> Metadata {
    #[cfg(unix)]
    let id = {
        use std::os::unix::fs::MetadataExt;
        (meta.dev(), meta.ino())
    };
    #[cfg(not(unix))]
    let id = (0, 0);
    Metadata {
        id,
        modified: meta
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |time| time.as_secs() as i64),
        len: meta.len(),
        file: meta.is_file(),
    }
}

fn missing<T>(result: io::Result<T>) -> Result<Option<T>, String> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

impl Probe for SystemProbe {
    fn file_chunk(
        &self,
        path: &Path,
        expected: Option<(u64, u64)>,
        offset: u64,
    ) -> Result<Option<FileRead>, String> {
        let Some(mut file) = missing(File::open(path))? else {
            return Ok(None);
        };
        let meta = metadata(&file.metadata().map_err(|e| e.to_string())?);
        if !meta.file {
            return Err("signal path is not a regular file".into());
        }
        let start = if expected == Some(meta.id) && offset <= meta.len {
            offset
        } else {
            0
        };
        file.seek(SeekFrom::Start(start))
            .map_err(|e| e.to_string())?;
        let mut bytes = Vec::new();
        file.take(FILE_CAP)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        Ok(Some(FileRead { meta, start, bytes }))
    }
}
