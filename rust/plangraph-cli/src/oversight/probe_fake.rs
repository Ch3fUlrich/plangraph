use super::probe::{FileRead, Metadata, Probe};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Default)]
pub(super) struct FakeProbe {
    pub files: BTreeMap<PathBuf, (Metadata, Vec<u8>)>,
    pub reads_fail: bool,
}

impl FakeProbe {
    pub fn file(&mut self, path: impl Into<PathBuf>, inode: u64, at: i64, data: impl AsRef<[u8]>) {
        let bytes = data.as_ref().to_vec();
        let meta = Metadata {
            id: (1, inode),
            modified: at,
            len: bytes.len() as u64,
            file: true,
        };
        self.files.insert(path.into(), (meta, bytes));
    }
}

impl Probe for FakeProbe {
    fn file_chunk(
        &self,
        path: &Path,
        expected: Option<(u64, u64)>,
        offset: u64,
    ) -> Result<Option<FileRead>, String> {
        if self.reads_fail {
            return Err("signal unreadable".into());
        }
        Ok(self.files.get(path).map(|(meta, bytes)| {
            let start = if expected == Some(meta.id) && offset <= meta.len {
                offset
            } else {
                0
            };
            FileRead {
                meta: meta.clone(),
                start,
                bytes: bytes[start as usize..].to_vec(),
            }
        }))
    }
}
