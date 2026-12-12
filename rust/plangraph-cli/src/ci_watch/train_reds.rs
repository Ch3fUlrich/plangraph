//! Select named failures from recent trains and keep recurring regressions.
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path};

pub(super) type RepoFailures = BTreeMap<String, BTreeSet<u64>>;
const RECENT_RED_TRAINS: usize = 10;

pub(crate) struct RustCase<'a> {
    pub package: &'a str,
    pub target: Option<(&'static str, &'a str)>,
    pub test: &'a str,
}

/// Decode a nextest binary ID and exact test name without accepting Cargo options as names.
pub(crate) fn rust_case(selector: &str) -> Option<RustCase<'_>> {
    let (binary, test) = selector.split_once(' ')?;
    let atom = |part: &str| {
        !part.is_empty()
            && (part.as_bytes()[0].is_ascii_alphanumeric() || part.starts_with('_'))
            && part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
    };
    let (package, target) = match binary.split_once("::") {
        Some((package, binary)) => {
            let (kind, name) = binary
                .strip_prefix("bin/")
                .map_or(("--test", binary), |name| ("--bin", name));
            if !atom(name) {
                return None;
            }
            (package, Some((kind, name)))
        }
        None => (binary, None),
    };
    (selector.len() <= 512 && atom(package) && test.split("::").all(atom)).then_some(RustCase {
        package,
        target,
        test,
    })
}

/// Validate each supported selector before CI Watch stores it or the host runs it.
pub(crate) fn replayable(test: &str) -> bool {
    valid_node(test) || rust_case(test).is_some()
}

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
    pr > 0 && replayable(test) && observations.entry(test.into()).or_default().insert(pr)
}

/// Read replayable failures observed in two independently published trains.
fn promoted(observations: &RepoFailures) -> BTreeSet<String> {
    observations
        .iter()
        .filter(|(name, prs)| prs.len() >= 2 && replayable(name))
        .map(|(name, _)| name.clone())
        .collect()
}

/// Include failures from the ten newest recorded red train PRs and any older recurring case.
pub(super) fn selected(observations: &RepoFailures) -> BTreeSet<String> {
    let recent: BTreeSet<_> = observations
        .values()
        .flatten()
        .copied()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .rev()
        .take(RECENT_RED_TRAINS)
        .collect();
    let mut tests = promoted(observations);
    tests.extend(
        observations
            .iter()
            .filter(|(name, prs)| !prs.is_disjoint(&recent) && replayable(name))
            .map(|(name, _)| name.clone()),
    );
    tests
}

#[cfg(test)]
#[path = "train_reds_tests.rs"]
mod tests;
