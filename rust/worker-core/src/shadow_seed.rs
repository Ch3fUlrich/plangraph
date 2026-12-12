//! Render a collector configuration from its operator-provided seed.
use serde_json::{json, Map, Value};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

pub struct ShadowSeed {
    role: String,
    config_dir: PathBuf,
    fields: Map<String, Value>,
}

impl ShadowSeed {
    /// Locate the operator seed beside the role environment file.
    pub fn path(config_dir: &Path, role: &str) -> PathBuf {
        config_dir.join(format!("{role}.seed.json"))
    }

    /// Read the seed for a role before starting its collector or launch.
    pub fn load(config_dir: &Path, role: &str) -> io::Result<Self> {
        if !crate::turn_budget::safe_name(role) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid shadow role",
            ));
        }
        let path = Self::path(config_dir, role);
        let bytes = fs::read(&path).map_err(|error| {
            let reason = if error.kind() == io::ErrorKind::NotFound {
                format!("missing shadow seed {}", path.display())
            } else {
                format!("cannot read shadow seed {}: {error}", path.display())
            };
            io::Error::new(error.kind(), reason)
        })?;
        let fields = serde_json::from_slice(&bytes).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "invalid shadow seed {}: expected a JSON object",
                    path.display()
                ),
            )
        })?;
        Ok(Self {
            role: role.to_owned(),
            config_dir: config_dir.to_owned(),
            fields,
        })
    }

    /// Fill defaults and bind the seed to the launched session and its transcript.
    pub fn render(mut self, home: &Path, session: &str, cwd: &Path) -> io::Result<Vec<u8>> {
        if !crate::turn_budget::safe_name(session) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid session id",
            ));
        }
        self.fields.insert("role".into(), json!(self.role));
        self.fields
            .entry("directory")
            .or_insert_with(|| json!(home.join(".local/state/plangraph/state-shadow")));
        self.fields
            .entry("quota")
            .or_insert_with(|| json!(self.config_dir.join("quota.json")));
        self.fields.insert("session_id".into(), json!(session));
        self.fields.insert(
            "transcript".into(),
            json!(crate::shadow_follow::transcript_for(home, session, cwd)),
        );
        let mut bytes = serde_json::to_vec_pretty(&self.fields).map_err(io::Error::other)?;
        bytes.push(b'\n');
        Ok(bytes)
    }
}
