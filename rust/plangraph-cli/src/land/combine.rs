//! Own the refs and artifacts created by one combined build.
use super::build::{self, BuildResult};
use super::cli::Build;
use super::train::{Manifest, PartIn};
use super::{git, push};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Project the distinct parts of waiting trains without discarding their parent and receipt bindings.
pub fn combine_parts(manifests: &[Manifest]) -> Result<Vec<PartIn>, String> {
    if manifests.len() < 2 {
        return Err("combine: needs at least two waiting trains".into());
    }
    source_parts(manifests)
}

/// Project source-train parts in order, including a single train being extended.
pub(super) fn source_parts(manifests: &[Manifest]) -> Result<Vec<PartIn>, String> {
    let mut names = BTreeSet::new();
    let mut heads = BTreeSet::new();
    let mut seen = BTreeMap::new();
    let mut parts = Vec::new();
    for manifest in manifests {
        if manifest.build.is_empty()
            || manifest.parts.is_empty()
            || !names.insert(&manifest.build)
            || !heads.insert(&manifest.train_sha)
        {
            return Err(format!(
                "combine: empty or repeated source {}",
                manifest.build
            ));
        }
        for part in &manifest.parts {
            let input = PartIn {
                pr: part.pr,
                head: part.head.clone(),
                parent: part.parent.clone(),
                receipt: part.receipt.clone(),
                own_base: part.own_base.clone(),
            };
            if let Some(index) = seen.get(&part.pr).copied() {
                if parts.get(index) != Some(&input) {
                    return Err(format!(
                        "combine: part #{} has conflicting source entries",
                        part.pr
                    ));
                }
            } else {
                seen.insert(part.pr, parts.len());
                parts.push(input);
            }
        }
    }
    Ok(parts)
}

pub(super) struct Artifacts<'a> {
    build: &'a Build,
    files: Vec<PathBuf>,
    hold: String,
    head: Option<String>,
    published: bool,
}

impl<'a> Artifacts<'a> {
    /// Reserve the combined build's open record and verify its destinations are fresh.
    pub(super) fn begin(build: &'a Build) -> Result<Self, String> {
        if build.name.is_empty()
            || !build
                .name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
        {
            return Err("combine: invalid build name".into());
        }
        let hold = format!("refs/land/hold/{}", build.name);
        git::require_absent_ref(&build.repo, &hold)?;
        git::require_absent_ref(&build.repo, &format!("refs/heads/{}", build.branch))?;
        let mut artifacts = Self {
            build,
            files: Vec::new(),
            hold,
            head: None,
            published: false,
        };
        for path in [
            artifacts.path("manifest"),
            artifacts.path("result"),
            push::manifest_path(&build.repo, &build.branch)?,
        ] {
            require_absent(&path)?;
        }
        std::fs::create_dir_all(&build.out).map_err(|e| e.to_string())?;
        artifacts.create("open", &build.open)?;
        Ok(artifacts)
    }

    /// Record the exact commit owned by this build's create-only hold.
    pub(super) fn held(&mut self, manifest: &Manifest) {
        self.head = Some(manifest.train_sha.clone());
    }

    /// Create complete artifacts before the branch can become available to push.
    pub(super) fn publish(
        &mut self,
        manifest: &Manifest,
        result: &BuildResult,
    ) -> Result<(), String> {
        self.create("manifest", manifest)?;
        self.create("result", result)?;
        build::publish_combined(&self.build.repo, &self.build.branch, manifest)?;
        self.published = true;
        Ok(())
    }

    /// Derive the artifact filename from the reserved build name.
    fn path(&self, kind: &str) -> PathBuf {
        self.build
            .out
            .join(format!("{}.{kind}.json", self.build.name))
    }

    /// Prepare a complete file and publish it without clobbering another build's artifact.
    fn create(&mut self, kind: &str, value: &impl serde::Serialize) -> Result<(), String> {
        let path = self.path(kind);
        let mut tmp =
            tempfile::NamedTempFile::new_in(&self.build.out).map_err(|e| e.to_string())?;
        serde_json::to_writer_pretty(&mut tmp, value).map_err(|e| e.to_string())?;
        tmp.persist_noclobber(&path)
            .map_err(|e| format!("cannot create {}: {e}", path.display()))?;
        self.files.push(path);
        Ok(())
    }
}

impl Drop for Artifacts<'_> {
    /// Release this attempt's hold and remove its files if publication failed.
    fn drop(&mut self) {
        if !self.published {
            for path in self.files.iter().rev() {
                if let Err(error) = std::fs::remove_file(path) {
                    eprintln!("combine: cannot remove {}: {error}", path.display());
                }
            }
        }
        if let Some(head) = &self.head {
            if let Err(error) = git::delete_owned_ref(&self.build.repo, &self.hold, head) {
                eprintln!("combine: cannot release {} at {head}: {error}", self.hold);
            }
        }
    }
}

/// Refuse an artifact path already reserved, including a broken symlink.
fn require_absent(path: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("{}: {error}", path.display())),
        Ok(_) => Err(format!(
            "combine: artifact already exists: {}",
            path.display()
        )),
    }
}
