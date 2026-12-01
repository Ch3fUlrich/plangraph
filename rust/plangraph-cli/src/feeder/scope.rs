use crate::paths::{paths_overlap, repo_relative};
use pg_worker_core::review_split::valid_diff_path;
use std::borrow::Cow;

/// Use the worker's repository path rules and collapse aliases in slash-delimited scopes.
pub(super) fn normalized(path: &str) -> Option<Cow<'_, str>> {
    if !valid_diff_path(path) {
        return None;
    }
    let relative = repo_relative(path);
    let normalized = if relative
        .split('/')
        .any(|part| part.is_empty() || part == ".")
    {
        Cow::Owned(
            relative
                .split('/')
                .filter(|part| !part.is_empty() && *part != ".")
                .collect::<Vec<_>>()
                .join("/"),
        )
    } else {
        Cow::Borrowed(relative)
    };
    (!normalized.trim().is_empty() && (normalized == path || valid_diff_path(&normalized)))
        .then_some(normalized)
}

/// Old keeper notes and run records can carry noncanonical or invalid paths.
pub(super) fn overlaps(a: &str, b: &str) -> bool {
    match (normalized(a), normalized(b)) {
        (Some(a), Some(b)) => paths_overlap(&a, &b),
        _ => true, // A scope we cannot interpret is unsafe to share with another writer.
    }
}
