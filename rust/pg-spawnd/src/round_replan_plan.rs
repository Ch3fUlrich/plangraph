//! Select the planning leg and group the counted files into bounded slices.
use super::{FileChange, Leg};

/// The strongest available planning leg; the name decides a tie so the choice is stable.
pub(crate) fn strongest_leg(legs: &[Leg]) -> Option<&Leg> {
    legs.iter()
        .filter(|l| l.planning && l.available)
        .max_by(|a, b| {
            a.intelligence
                .total_cmp(&b.intelligence)
                .then_with(|| b.name.cmp(&a.name))
        })
}

fn generated(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    name == "Cargo.lock"
        || name.ends_with(".lock")
        || name.contains(".generated.")
        || name.contains("_generated.")
        || path.split('/').any(|part| part == "generated")
}

/// Changed files that count toward the slice size.
pub(crate) fn counted(files: &[FileChange]) -> Vec<FileChange> {
    let mut kept: Vec<_> = files
        .iter()
        .filter(|f| !generated(&f.path))
        .cloned()
        .collect();
    kept.sort_by(|a, b| a.path.cmp(&b.path));
    kept
}

/// Greedy grouping by path order: a group closes before it would pass `target` lines; a file
/// above the target stands alone.
#[cfg(test)]
pub(crate) fn group_files(files: &[FileChange], target: u64) -> Vec<Vec<String>> {
    let (mut groups, mut current, mut lines) = (vec![], vec![], 0u64);
    for file in files {
        if !current.is_empty() && lines + file.lines > target {
            groups.push(std::mem::take(&mut current));
            lines = 0;
        }
        current.push(file.path.clone());
        lines += file.lines;
    }
    if !current.is_empty() {
        groups.push(current);
    }
    groups
}

/// Identify shared test entry points whose changes must land in their own slices.
pub(crate) fn shared_test_runner(path: &str) -> bool {
    matches!(
        path,
        ".github/workflows/tests.yml"
            | "pyproject.toml"
            | "rust/.config/nextest.toml"
            | "tests/conftest.py"
            | "rust/plangraph-cli/src/ci_select/entry.rs"
    ) || matches!(
        path.strip_prefix("tools/")
            .and_then(|name| name.strip_suffix(".py")),
        Some("affected_tests" | "pgtest" | "preflight")
    )
}

/// The current selectors are isolated whenever they change.
#[test]
fn alpha_regression_current_shared_test_runners_get_isolated_slices() {
    assert!(shared_test_runner(
        "rust/plangraph-cli/src/ci_select/entry.rs"
    ));
    assert!(shared_test_runner("tools/pgtest.py"));
}
