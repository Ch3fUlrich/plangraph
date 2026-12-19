//! Import commit identities from a git-filter-repo rewrite without editing keeper evidence.

#[cfg(unix)]
pub(crate) mod storage;

#[cfg(unix)]
use serde::Serialize;
#[cfg(unix)]
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
#[cfg(unix)]
use std::collections::BTreeSet;
#[cfg(unix)]
use std::path::Path;

#[cfg(unix)]
type Pairs = BTreeMap<String, String>;

#[cfg(unix)]
struct CommitMap {
    digest: String,
    pairs: Pairs,
}

#[cfg(unix)]
impl CommitMap {
    /// Hash the exact file and validate its header and full object names.
    fn parse(bytes: &[u8]) -> Result<Self, String> {
        let mut lines = std::str::from_utf8(bytes)
            .map_err(|_| "commit-map is not UTF-8")?
            .lines();
        if !lines
            .next()
            .is_some_and(|line| line.split_ascii_whitespace().eq(["old", "new"]))
        {
            return Err("commit-map header must be 'old new'".into());
        }
        let mut pairs = Pairs::new();
        let mut width = None;
        for (index, line) in lines.enumerate() {
            let mut fields = line.split_ascii_whitespace();
            let valid = match (fields.next(), fields.next(), fields.next()) {
                (Some(old), Some(new), None)
                    if is_oid(old) && is_oid(new) && old.len() == new.len() && !is_zero(old) =>
                {
                    old.len() == *width.get_or_insert(old.len())
                        && pairs.insert(old.into(), new.into()).is_none()
                }
                _ => false,
            };
            if !valid {
                return Err(format!(
                    "invalid or duplicate commit-map line {}",
                    index + 2
                ));
            }
        }
        if pairs.is_empty() {
            return Err("commit-map has no pairs".into());
        }
        Ok(Self {
            digest: format!("{:x}", Sha256::digest(bytes)),
            pairs,
        })
    }
}

/// A full lowercase Git SHA-1 or SHA-256 object name.
#[cfg(unix)]
pub(crate) fn is_oid(value: &str) -> bool {
    matches!(value.len(), 40 | 64)
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Git filter-repo uses the all-zero object name for a removed commit.
#[cfg(unix)]
pub(crate) fn is_zero(value: &str) -> bool {
    value.bytes().all(|byte| byte == b'0')
}

/// A project-scoped snapshot of the recorded history rewrites.
#[derive(Default)]
pub struct Aliases {
    #[cfg(unix)]
    pairs: Pairs,
    resolved: BTreeMap<String, Option<String>>,
}

impl Aliases {
    /// Combine prior and proposed aliases, keeping identity rows as audit records.
    #[cfg(unix)]
    pub(crate) fn from_pairs<'a>(
        rows: impl IntoIterator<Item = (&'a String, &'a String)>,
    ) -> Result<Self, String> {
        let mut pairs = Pairs::new();
        for (old, new) in rows {
            match pairs.get(old) {
                Some(previous) if previous != old && previous != new && new != old => {
                    return Err(format!("conflicting commit aliases for {old}"));
                }
                Some(_) if old == new => {}
                _ => {
                    pairs.insert(old.clone(), new.clone());
                }
            }
        }
        let mut resolved = BTreeMap::new();
        for old in pairs.keys() {
            let mut path = BTreeSet::new();
            let mut current = old;
            let target = loop {
                if let Some(target) = resolved.get(current) {
                    break Option::<String>::clone(target);
                }
                if !path.insert(current) {
                    return Err(format!("commit alias cycle at {current}"));
                }
                match pairs.get(current) {
                    Some(next) if is_zero(next) => break None,
                    Some(next) if next != current => current = next,
                    _ => break Some(current.clone()),
                }
            };
            for entry in path {
                resolved.insert(entry.clone(), target.clone());
            }
        }
        Ok(Self { pairs, resolved })
    }

    /// Return the usable Git object name, preserving unmapped object names.
    pub fn resolve<'a>(&'a self, sha: &'a str) -> Option<&'a str> {
        match self.resolved.get(sha) {
            Some(target) => target.as_deref(),
            None => Some(sha),
        }
    }

    /// Load one project's map when the caller selects a Keeper schema.
    pub fn configured(project: &str) -> Result<Self, String> {
        if std::env::var_os("PG_SCHEMA").is_none() {
            return Ok(Self::default());
        }
        #[cfg(unix)]
        return storage::read(&std::env::vars().collect(), project, false);
        #[cfg(not(unix))]
        {
            let _ = project;
            Err("Keeper commit aliases require a Unix client".into())
        }
    }

    /// Resolve a recorded object name required by a Git operation.
    pub fn required<'a>(&'a self, sha: &'a str) -> Result<&'a str, String> {
        self.resolve(sha)
            .ok_or_else(|| format!("commit {sha} was removed"))
    }

    /// Compare two recorded identities, excluding commits removed by the rewrite.
    pub fn same(&self, left: &str, right: &str) -> bool {
        self.resolve(left)
            .is_some_and(|left| self.resolve(right) == Some(left))
    }

    /// Summarize evidence coverage under this alias graph.
    #[cfg(unix)]
    fn audit(&self, evidence: impl IntoIterator<Item = String>) -> Audit {
        let mut report = Audit::default();
        for sha in evidence {
            report.evidence_rows += 1;
            if !self.pairs.contains_key(&sha) {
                report.unmapped_shas.insert(sha);
            } else if self.resolve(&sha).is_none() {
                report.removed_shas.insert(sha);
            } else {
                report.mapped_evidence_rows += 1;
            }
        }
        report
    }
}

#[cfg(unix)]
#[derive(Default, Serialize)]
struct Audit {
    evidence_rows: usize,
    mapped_evidence_rows: usize,
    unmapped_shas: BTreeSet<String>,
    removed_shas: BTreeSet<String>,
}

#[cfg(unix)]
const USAGE: &str = "usage: plangraph keeper commit-map load --project NAME --file FILE [--dry-run]\n       plangraph keeper commit-map ancestor --project NAME --repo DIR --ancestor SHA --descendant SHA";

/// Load a filter-repo map or compare two historical object names in a rewritten checkout.
#[cfg(unix)]
pub fn cli(env: &BTreeMap<String, String>, args: &[String]) -> Result<serde_json::Value, String> {
    let (verb, options) = args.split_first().ok_or(USAGE)?;
    match (verb.as_str(), options) {
        ("load", [project_flag, project, file_flag, file, rest @ ..])
            if project_flag == "--project"
                && file_flag == "--file"
                && (rest.is_empty() || rest == ["--dry-run"]) =>
        {
            storage::load(env, project, Path::new(file), !rest.is_empty()).map(|(report, _)| report)
        }
        (
            "ancestor",
            [project_flag, project, repo_flag, repo, ancestor_flag, ancestor, descendant_flag, descendant],
        ) if project_flag == "--project"
            && repo_flag == "--repo"
            && ancestor_flag == "--ancestor"
            && descendant_flag == "--descendant" =>
        {
            storage::ancestor(env, project, Path::new(repo), ancestor, descendant)
        }
        _ => Err(USAGE.into()),
    }
}
