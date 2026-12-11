//! Promote named pytest regressions only after observations from two separate trains.
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path};

pub(super) type RepoFailures = BTreeMap<String, BTreeSet<u64>>;

/// Check one exact pytest selector before allowing CI logs to supply an argument.
pub(crate) fn valid_node(test: &str) -> bool {
    let Some((file, node)) = test.split_once("::") else {
        return false;
    };
    file.starts_with("tests/")
        && file.ends_with(".py")
        && Path::new(file)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
        && !file.contains('\\')
        && !node.is_empty()
        && test.len() <= 512
        && !test.chars().any(char::is_control)
}

/// A rerun of one PR confirms the same train and does not advance the recurrence count.
pub(super) fn note(observations: &mut RepoFailures, pr: u64, test: &str) -> bool {
    pr > 0 && valid_node(test) && observations.entry(test.into()).or_default().insert(pr)
}

/// Read replayable failures observed in two independently published trains.
pub(super) fn promoted(observations: &RepoFailures) -> BTreeSet<String> {
    observations
        .iter()
        .filter(|(name, prs)| prs.len() >= 2 && valid_node(name))
        .map(|(name, _)| name.clone())
        .collect()
}

#[cfg(test)]
#[path = "train_reds_tests.rs"]
mod tests;
