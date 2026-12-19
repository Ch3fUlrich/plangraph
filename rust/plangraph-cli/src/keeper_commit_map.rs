//! Resolve the recorded commit aliases used by GO and landing evidence.

#[cfg(unix)]
mod storage;

use std::collections::BTreeMap;
#[cfg(unix)]
use std::collections::BTreeSet;

/// Git filter-repo uses the all-zero object name for a removed commit.
#[cfg(unix)]
pub(crate) fn is_zero(value: &str) -> bool {
    value.bytes().all(|byte| byte == b'0')
}

/// A project-scoped snapshot of the recorded history rewrites.
#[derive(Default)]
pub struct Aliases {
    resolved: BTreeMap<String, Option<String>>,
}

impl Aliases {
    /// Combine prior and proposed aliases, keeping identity rows as audit records.
    #[cfg(unix)]
    pub(crate) fn from_pairs<'a>(
        rows: impl IntoIterator<Item = (&'a String, &'a String)>,
    ) -> Result<Self, String> {
        let mut pairs = BTreeMap::<String, String>::new();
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
        Ok(Self { resolved })
    }

    /// Return the usable Git object name, preserving unmapped object names.
    pub(crate) fn resolve<'a>(&'a self, sha: &'a str) -> Option<&'a str> {
        match self.resolved.get(sha) {
            Some(target) => target.as_deref(),
            None => Some(sha),
        }
    }

    /// Load one project's map when the caller selects a Keeper schema.
    pub(crate) fn configured(project: &str) -> Result<Self, String> {
        if std::env::var_os("PG_SCHEMA").is_none() {
            return Ok(Self::default());
        }
        #[cfg(unix)]
        return storage::read(&std::env::vars().collect(), project);
        #[cfg(not(unix))]
        {
            let _ = project;
            Err("Keeper commit aliases require a Unix client".into())
        }
    }

    /// Resolve a recorded object name required by a Git operation.
    pub(crate) fn required<'a>(&'a self, sha: &'a str) -> Result<&'a str, String> {
        self.resolve(sha)
            .ok_or_else(|| format!("commit {sha} was removed"))
    }

    /// Compare two recorded identities, excluding commits removed by the rewrite.
    pub(crate) fn same(&self, left: &str, right: &str) -> bool {
        self.resolve(left)
            .is_some_and(|left| self.resolve(right) == Some(left))
    }
}
