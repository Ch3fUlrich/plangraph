//! Review interpreters are authorized by the owning supervisor before use.

use pg_worker_core::{
    run::{record::valid_run_id, record_io::atomic_write_private},
    writer_families::{probe_review_helpers, ReviewPython},
};
use serde_json::Value;
use std::{
    fs, io,
    path::{Path, PathBuf},
};

const ADMISSIONS: &str = "review-python-admissions";

fn receipt_path(state: &Path, id: &str) -> Result<PathBuf, String> {
    if !valid_run_id(id) {
        return Err("invalid run ID for review interpreter admission".into());
    }
    let directory = state.join(ADMISSIONS);
    match fs::symlink_metadata(&directory) {
        Ok(metadata) if !metadata.is_dir() => {
            return Err("unsafe review interpreter admission directory".into());
        }
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.to_string()),
        _ => {}
    }
    Ok(directory.join(format!("{id}.json")))
}

pub(super) fn save_override(state: &Path, id: &str, pin: &ReviewPython) -> Result<(), String> {
    let path = receipt_path(state, id)?;
    let bytes = serde_json::to_vec(pin).map_err(|error| error.to_string())?;
    atomic_write_private(&path, &bytes).map_err(|error| error.to_string())
}

fn saved_override(state: &Path, id: &str) -> Result<Option<Value>, String> {
    let path = receipt_path(state, id)?;
    match path.try_exists() {
        Ok(false) => Ok(None),
        Ok(true) => super::commands::read_record(&path).map(Some),
        Err(error) => Err(error.to_string()),
    }
}

/// The admission directory cannot be part of a writer's sandbox.
pub(super) fn protect_admissions<'a>(
    state: &Path,
    roots: impl IntoIterator<Item = &'a Path>,
) -> Result<(), String> {
    let directory = state
        .canonicalize()
        .map_err(|error| error.to_string())?
        .join(ADMISSIONS);
    for root in roots {
        let root = match root.canonicalize() {
            Ok(path) => path,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.to_string()),
        };
        if directory.starts_with(&root) || root.starts_with(&directory) {
            return Err("writer sandbox overlaps supervisor review interpreter admissions".into());
        }
    }
    Ok(())
}

/// Select a pinned or managed interpreter from the owning supervisor and verify its imports.
pub(crate) fn admit_review_python(
    record: &Value,
    repo: &Path,
    tool_path: &str,
    state: &Path,
    id: &str,
) -> Result<ReviewPython, String> {
    let python = configured_review_python(record, repo, state, id)?;
    let command = || {
        let mut command = python.command();
        command.env("PATH", tool_path);
        command
    };
    probe_review_helpers(&command)?;
    let mut help = command();
    help.args(["-m", "plangraph.spawner.cli", "--help"])
        .stdin(std::process::Stdio::null());
    let output =
        pg_worker_core::host_command::capture(&mut help, std::time::Duration::from_secs(20))
            .map_err(|error| {
                format!("managed interpreter could not probe the review spawner: {error}")
            })?;
    if !output.status.success() {
        let detail = pg_worker_core::redact::redact(String::from_utf8_lossy(&output.stderr).trim());
        return Err(format!(
            "managed interpreter could not load the review spawner ({}): {detail}",
            output.status
        ));
    }
    Ok(python)
}

/// Validate a record pin against current settings or a protected override admission.
pub(crate) fn configured_review_python(
    record: &Value,
    repo: &Path,
    state: &Path,
    id: &str,
) -> Result<ReviewPython, String> {
    let registry = crate::prompt::repos();
    let entry = registry.get("plangraph");
    let checkout = entry.map_or_else(|| repo.to_owned(), |repo| PathBuf::from(&repo.root));
    let checkout = checkout.canonicalize().map_err(|error| error.to_string())?;
    let managed = entry
        .and_then(|repo| repo.python.as_ref())
        .map(PathBuf::from);
    let roots = entry
        .into_iter()
        .flat_map(|repo| &repo.import_roots)
        .map(|root| checkout.join(root))
        .collect::<Vec<_>>();
    let setting = std::env::var_os("PG_SPAWND_PYTHON").map(PathBuf::from);
    let configured = setting.as_ref().or(managed.as_ref());
    let record_pin = record.get("review_python").filter(|value| !value.is_null());
    let admitted = if setting.is_none() {
        saved_override(state, id)?
    } else {
        None
    };
    if let Some(value) = record_pin.or(admitted.as_ref()) {
        let saved = ReviewPython::from_saved(value)?;
        if saved.checkout != checkout || saved.roots != roots {
            return Err(
                "saved interpreter does not match the owning host checkout or import roots".into(),
            );
        }
        let authorized = match admitted.as_ref() {
            Some(admitted) => saved.supervisor_override && admitted == value,
            None => configured == Some(&saved.program),
        };
        if !authorized {
            return Err("saved interpreter does not match the owning host settings".into());
        }
        return Ok(saved);
    }
    let program = configured.ok_or("owning host has no managed review interpreter")?;
    ReviewPython::admit(program.clone(), checkout, roots, setting.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writer_roots_must_exclude_supervisor_admissions() {
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path();
        let run = state.join("runs/run-fixture");
        let admissions = state.join(ADMISSIONS);
        fs::create_dir_all(&run).unwrap();
        fs::create_dir_all(&admissions).unwrap();
        assert!(protect_admissions(state, [run.as_path()]).is_ok());
        assert!(protect_admissions(state, [state]).is_err());
        assert!(protect_admissions(state, [admissions.as_path()]).is_err());
        #[cfg(unix)]
        {
            let alias = state.join("alias");
            std::os::unix::fs::symlink(&admissions, &alias).unwrap();
            assert!(protect_admissions(state, [alias.as_path()]).is_err());
        }
    }
}
