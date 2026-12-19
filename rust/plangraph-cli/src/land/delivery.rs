//! Keep the original part identities bound to the verified train object.
use super::{git, train::Manifest};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Deserialize, Serialize)]
struct FrozenParts {
    train: String,
    heads: Vec<String>,
}

/// Read the originally reviewed part IDs for one frozen train.
pub(super) fn source_heads(repo: &Path, head: &str) -> Result<Option<Vec<String>>, String> {
    Ok(read(&directory(repo)?.join(format!("{head}.json")))?.map(|row| row.heads))
}

/// Archive the verified part heads independently of their live pull request refs.
pub(super) fn record(repo: &Path, manifest: &Manifest) -> Result<(), String> {
    let folder = directory(repo)?;
    pg_worker_core::run::record_io::ensure_private_dir(&folder)
        .map_err(|error| error.to_string())?;
    let binding = FrozenParts {
        train: manifest.train_sha.clone(),
        heads: manifest
            .parts
            .iter()
            .map(|part| part.head.clone())
            .collect(),
    };
    let file = folder.join(format!("{}.json", binding.train));
    let _guard = crate::atomic::lock(&file).map_err(|error| error.to_string())?;
    if let Some(previous) = read(&file)? {
        return if previous.train == binding.train && previous.heads == binding.heads {
            Ok(())
        } else {
            Err(format!(
                "train {} has a different frozen part binding",
                binding.train
            ))
        };
    }
    let bytes = serde_json::to_vec(&binding).map_err(|error| error.to_string())?;
    pg_worker_core::run::record_io::atomic_write_private(&file, &bytes)
        .map_err(|error| error.to_string())
}

/// Return each archived train's exact originally reviewed heads, keyed by train commit.
pub(crate) fn heads(repo: &Path) -> Result<BTreeMap<String, Vec<String>>, String> {
    let folder = directory(repo)?;
    let entries = match std::fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(error) => return Err(error.to_string()),
    };
    let mut result = BTreeMap::new();
    for entry in entries {
        let path = entry.map_err(|error| error.to_string())?.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        if let Some(row) = read(&path)? {
            result.insert(row.train, row.heads);
        }
    }
    Ok(result)
}

/// Frozen delivery receipts belong to the Git common directory of their own repository.
fn directory(repo: &Path) -> Result<PathBuf, String> {
    let common = git::out(
        repo,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    Ok(Path::new(&common).join("plangraph/train-parts"))
}

/// Read only an exact train-bound receipt.
fn read(path: &Path) -> Result<Option<FrozenParts>, String> {
    crate::atomic::regular(path).map_err(|error| error.to_string())?;
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    let row: FrozenParts = serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
    if path.file_stem().and_then(|stem| stem.to_str()) != Some(row.train.as_str())
        || !super::chain::full_sha(&row.train)
        || !row.heads.iter().all(|head| super::chain::full_sha(head))
    {
        return Err("invalid frozen delivery binding".into());
    }
    Ok(Some(row))
}
