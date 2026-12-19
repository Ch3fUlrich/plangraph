//! Activate verified user release binaries and refresh the enrolled process reader.
use super::{binary_dir, projections, publish, release_inputs_clean, ReleaseReceipt, ReleaseStamp};
use crate::deploy_manifest::stamp::ArtifactRecord;
#[cfg(target_os = "linux")]
use crate::land::deploy_host::{RealSys, Sys};
use std::{collections::BTreeMap, fs, io, io::Write, path::Path};

pub(super) struct InstallHost<'a> {
    pub(super) home: &'a Path,
    #[cfg(target_os = "linux")]
    pub(super) name: &'a str,
    #[cfg(target_os = "linux")]
    pub(super) sys: &'a dyn Sys,
}

impl<'a> InstallHost<'a> {
    /// Use the local host's commands with the caller's rollout identity.
    pub(super) fn local(home: &'a Path, _name: &'a str) -> Self {
        Self {
            home,
            #[cfg(target_os = "linux")]
            name: _name,
            #[cfg(target_os = "linux")]
            sys: &RealSys,
        }
    }

    /// Refresh the enrolled Linux reader from a verified release receipt.
    pub(super) fn refresh_reader(&self, _repo: &Path, _receipt: &ReleaseReceipt) -> io::Result<()> {
        #[cfg(target_os = "linux")]
        super::process_reader::refresh(_repo, self, _receipt, &mut io::stdout().lock())?;
        Ok(())
    }
}

/// Publish both newly compiled and transferred binaries under the same receipt contract.
pub(super) fn publish_release(
    repo: &Path,
    host: &InstallHost<'_>,
    stamp: &Path,
    release: &ReleaseStamp,
    artifacts: &Path,
    names: &[String],
    producer: Option<&ReleaseReceipt>,
) -> io::Result<()> {
    let bin = binary_dir(host.home);
    fs::create_dir_all(&bin)?;
    let mut digests = BTreeMap::new();
    for name in names {
        let out = bin.join(name);
        let expected = producer.map(|receipt| receipt.binaries[name].sha256.as_str());
        let digest = publish(&artifacts.join(name), &out, expected)?;
        digests.insert(
            name.clone(),
            ArtifactRecord {
                sha256: digest,
                release_stamp: release.digest.clone(),
            },
        );
        println!("RELEASE INSTALLED {}", out.display());
    }
    projections::refresh(host.home)?;
    if ReleaseStamp::from_repo(repo)? != *release || !release_inputs_clean(repo)? {
        return Err(io::Error::other(
            "checkout release inputs changed during publication",
        ));
    }
    let receipt = ReleaseReceipt {
        schema: 2,
        build_head: producer.map_or_else(
            || release.head.clone(),
            |receipt| receipt.build_head.clone(),
        ),
        activated_head: Some(release.head.clone()),
        rust_tree: release.rust_tree.clone(),
        binaries: digests,
    };
    receipt.save(stamp)?;
    let dir = stamp
        .parent()
        .ok_or_else(|| io::Error::other("release stamp has no directory"))?;
    let mut staged = tempfile::NamedTempFile::new_in(dir)?;
    writeln!(staged, "{}", release.rust_tree)?;
    staged.as_file().sync_all()?;
    staged.persist(stamp).map_err(|err| err.error)?;
    host.refresh_reader(repo, &receipt)
}
