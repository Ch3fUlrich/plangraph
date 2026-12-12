//! Select file-disjoint READY stacks for the driver.
use super::build::part_paths;
use super::train::PartIn;
use super::{chain, git, split};
use serde::Deserialize;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

#[derive(Deserialize)]
pub(super) struct Capacity {
    pub ready: PathBuf,
    pub free_hosts: usize,
    pub free_runners: usize,
    #[serde(default)]
    pub publish: bool,
}

/// Choose READY stack prefixes within train and slot capacity and outside active train paths.
pub(super) fn select(
    repo: &Path,
    base: &str,
    ready: &[PartIn],
    active: &[PartIn],
    free_hosts: usize,
    free_runners: usize,
    cap: usize,
) -> Result<Vec<Vec<PartIn>>, String> {
    let slots = free_hosts.min(free_runners);
    if slots == 0 || cap == 0 {
        return Ok(Vec::new());
    }
    let mut prs = BTreeSet::new();
    let mut heads = BTreeSet::new();
    let mut eligible = Vec::new();
    for part in ready {
        part.check_receipt()?;
        if part.pr == 0
            || !chain::full_sha(&part.head)
            || !prs.insert(part.pr)
            || !heads.insert(&part.head)
        {
            return Err(format!(
                "admission: invalid or repeated READY part #{}",
                part.pr
            ));
        }
        if !git::is_ancestor(repo, &part.head, base)? {
            eligible.push(part.clone());
        }
    }
    let mut occupied = paths(repo, base, active)?;
    let mut selected = Vec::new();
    for mut stack in split::stacks(&eligible) {
        if selected.len() == slots {
            break;
        }
        stack.truncate(cap);
        if !available(repo, base, active, &stack)? {
            continue;
        }
        let changed = paths(repo, base, &stack)?;
        if changed
            .iter()
            .any(|candidate| occupied.iter().any(|path| overlaps(candidate, path)))
        {
            continue;
        }
        occupied.extend(changed);
        selected.push(stack);
    }
    Ok(selected)
}

/// Only a landed parent or an exact parent in this candidate can satisfy a stack dependency.
fn available(repo: &Path, base: &str, active: &[PartIn], stack: &[PartIn]) -> Result<bool, String> {
    for part in stack {
        if active
            .iter()
            .any(|held| held.pr == part.pr || held.head == part.head)
        {
            return Ok(false);
        }
        if let Some(parent) = part.parent.as_ref().filter(|_| part.own_base.is_none()) {
            if !chain::full_sha(&parent.head)
                || !stack
                    .iter()
                    .any(|member| member.pr == parent.pr && member.head == parent.head)
                    && !git::is_ancestor(repo, &parent.head, base)?
            {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// Collect exact Git paths while keeping non-UTF-8 file names distinct.
fn paths(repo: &Path, base: &str, parts: &[PartIn]) -> Result<BTreeSet<Vec<u8>>, String> {
    let mut all = BTreeSet::new();
    for part in parts {
        let base = part.own_base.as_deref().unwrap_or(base);
        let parent = part.parent.as_ref().filter(|_| part.own_base.is_none());
        all.extend(part_paths(repo, base, &part.head, parent)?);
    }
    Ok(all)
}

/// A file and an entry beneath the same name conflict just as two equal paths do.
fn overlaps(left: &[u8], right: &[u8]) -> bool {
    left == right
        || left
            .strip_prefix(right)
            .is_some_and(|rest| rest.starts_with(b"/"))
        || right
            .strip_prefix(left)
            .is_some_and(|rest| rest.starts_with(b"/"))
}

#[cfg(test)]
#[path = "admission_tests.rs"]
mod tests;
