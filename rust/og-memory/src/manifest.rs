//! The import and scan manifest: one entry per input, counts, atomic write.
use crate::import::{Entry, Status};
use serde::Serialize;
use std::{fs, io, io::Write, path::Path};

#[derive(Debug, Clone, Serialize)]
pub struct ProjectReport {
    /// Claude project directory name; the provenance prefix of its records.
    pub dir: String,
    pub project: Option<String>,
    pub entries: Vec<Entry>,
    pub excluded: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Counts {
    pub inputs: usize,
    pub verified: usize,
    pub duplicate: usize,
    pub retained_blocked: usize,
    pub would_write: usize,
    pub supersedes: usize,
    pub transport_failures: usize,
    pub excluded: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct Manifest {
    pub version: u32,
    pub mode: &'static str,
    pub actor: String,
    pub started_unix: u64,
    pub finished_unix: u64,
    pub counts: Counts,
    pub projects: Vec<ProjectReport>,
}

impl Manifest {
    pub fn new(mode: &'static str, actor: &str, started_unix: u64) -> Self {
        Self {
            version: 1,
            mode,
            actor: actor.into(),
            started_unix,
            finished_unix: started_unix,
            counts: Counts::default(),
            projects: vec![],
        }
    }
    pub fn finish(&mut self, finished_unix: u64) {
        self.finished_unix = finished_unix;
        let mut c = Counts::default();
        for p in &self.projects {
            c.excluded += p.excluded.len();
            for e in &p.entries {
                c.inputs += 1;
                match e.status {
                    Status::Verified => c.verified += 1,
                    Status::Duplicate => c.duplicate += 1,
                    Status::Blocked => c.retained_blocked += 1,
                    Status::WouldWrite => c.would_write += 1,
                }
                c.supersedes += usize::from(e.supersedes);
                c.transport_failures += usize::from(e.transport_failure());
            }
        }
        self.counts = c;
    }
    /// 0: nothing blocked. 2: only content refusals (loss-accounted, originals
    /// kept). 1: a transport or verification failure; rerun after recovery.
    pub fn exit_code(&self) -> i32 {
        if self.counts.transport_failures > 0 {
            1
        } else if self.counts.retained_blocked > 0 {
            2
        } else {
            0
        }
    }
    pub fn summary(&self) -> String {
        let c = &self.counts;
        format!(
            "{} inputs={} verified={} duplicate={} retained_blocked={} would_write={} supersedes={} transport_failures={} excluded={}",
            self.mode, c.inputs, c.verified, c.duplicate, c.retained_blocked,
            c.would_write, c.supersedes, c.transport_failures, c.excluded
        )
    }
}

/// Write `value` as pretty JSON through a temporary file and rename, mode 0600.
pub fn write_json_atomic(path: &Path, value: &impl Serialize) -> io::Result<()> {
    let text = serde_json::to_vec_pretty(value).map_err(io::Error::other)?;
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    {
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&tmp)?;
        file.write_all(&text)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
    }
    fs::rename(&tmp, path)
}
