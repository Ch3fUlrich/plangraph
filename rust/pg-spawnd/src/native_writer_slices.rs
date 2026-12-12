use super::Host;
use serde_json::Value;
use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    time::Duration,
};

impl Host {
    /// Publish the same artifact paths to the active and persisted writer records.
    pub(super) fn bind_writer_artifact_paths(&self, record: &mut Value) {
        let (status, slices) = self.writer_artifact_paths(record);
        record["writer_status_path"] = serde_json::json!(status);
        record["writer_slices_path"] = serde_json::json!(slices);
    }

    pub(super) fn writer_artifact_paths(&self, record: &Value) -> (PathBuf, PathBuf) {
        let status = record["writer_status_path"]
            .as_str()
            .map(PathBuf::from)
            .unwrap_or_else(|| self.reviews.join("status.txt"));
        let slices = record["writer_slices_path"]
            .as_str()
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                if status == self.reviews.join("status.txt") {
                    self.reviews.join("slices.json")
                } else {
                    status.with_extension("slices.json")
                }
            });
        (status, slices)
    }

    pub(super) fn register_writer_slices(
        &self,
        record: &Value,
        head: &str,
    ) -> Result<Option<Value>, String> {
        let (status, slices) = self.writer_artifact_paths(record);
        if !regular_artifact(&slices)
            .map_err(|error| format!("malformed writer slices: {error}"))?
            || !regular_artifact(&status)?
        {
            return Ok(None);
        }
        // Use the installed client and the host's keeper authority, outside the writer checkout.
        let mut command = self.command("plangraph");
        command
            .current_dir(&self.repo)
            .args(["slices", "define"])
            .arg(slices)
            .arg("--status")
            .arg(status)
            .args(["--head", head, "--owned-slices"])
            .arg(serde_json::json!(crate::native_writer::writer_slice_keys(record)).to_string());
        let (code, stdout, stderr) = crate::adapter::run_command(command, Duration::from_secs(120))
            .map_err(|error| error.into_error_data().message.into_owned())?;
        if code != 0 {
            if stderr.starts_with("slices define: invalid writer slice:") {
                return Err(format!("malformed writer slices: {stderr}"));
            }
            return Err(format!("plangraph slices define exited {code}: {stderr}"));
        }
        serde_json::from_slice(&stdout)
            .map(Some)
            .map_err(|error| format!("invalid slice report: {error}"))
    }
}

fn regular_artifact(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => Ok(true),
        Ok(_) => Err(format!("{}: expected a regular file", path.display())),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("{}: {error}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn shared_review_directory_derives_distinct_slice_artifacts_from_status_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let reviews = tmp.path().join("reviews");
        let first = reviews.join("status-first.txt");
        let second = reviews.join("status-second.txt");
        let record = json!({
            "run_id":"run-slices",
            "cwd": tmp.path(), "repo": tmp.path(), "review_dir": reviews,
            "tool_path": tmp.path().join("no-tools"),
            "writer_status_path": first,
        });
        let host = Host::from_request(
            &json!({}),
            &record,
            tmp.path().join("state/runs/run-slices/record.json"),
        )
        .unwrap();
        assert_eq!(
            host.writer_artifact_paths(&record).1,
            first.with_extension("slices.json")
        );
        let mut other = record.clone();
        other["writer_status_path"] = json!(second);
        assert_eq!(
            host.writer_artifact_paths(&other).1,
            second.with_extension("slices.json")
        );
        assert_eq!(
            host.register_writer_slices(&record, &"a".repeat(40)),
            Ok(None)
        );
    }
}
