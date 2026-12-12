//! Select integration targets and unit test filters for an affected Rust check.

use super::Result;
use pg_worker_core::writer_families::python_command;
use std::collections::BTreeSet;
use std::path::Path;

/// Find repository tests that explicitly refer to a changed path or module.
pub(super) fn references(root: &Path, paths: &[String]) -> Result<BTreeSet<String>> {
    let mut references = BTreeSet::new();
    if !root.join("tools/preflight.py").is_file() {
        return Ok(references);
    }
    for batch in reference_batches(paths) {
        let output = python_command(None)
            .args(["tools/preflight.py", "brief-tests", "--"])
            .args(batch)
            .current_dir(root)
            .env_remove("GITHUB_OUTPUT")
            .output()
            .map_err(|error| format!("brief-tests: {error}"))?;
        if !output.status.success() {
            return Err(format!(
                "brief-tests: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        let files = serde_json::from_slice::<Vec<String>>(&output.stdout)
            .map_err(|error| format!("invalid brief test inventory: {error}"))?;
        references.extend(files.into_iter().filter(|file| file.starts_with("rust/")));
    }
    Ok(references)
}

/// Bound both the Python argv and its Git argv, which expands each path to two quoted patterns.
fn reference_batches(mut paths: &[String]) -> impl Iterator<Item = &[String]> {
    const BUDGET: usize = if cfg!(windows) { 28_000 } else { 96_000 };
    std::iter::from_fn(move || {
        if paths.is_empty() {
            return None;
        }
        let mut size = 0;
        let count = paths
            .iter()
            .take_while(|path| {
                size += 4 * path.len() + 32;
                size <= BUDGET
            })
            .count()
            .max(1);
        let (batch, rest) = paths.split_at(count);
        paths = rest;
        Some(batch)
    })
}

/// Integration tests that read every Rust file in the workspace, so any Rust change can break them.
const REPOSITORY_RULE_TESTS: [(&str, &str); 2] = [
    ("rust/worker-core", "executable_fixtures"),
    ("rust/pg-hook", "unix_header"),
];

#[derive(Default)]
pub(super) struct Affected {
    pub(super) integration: BTreeSet<String>,
    pub(super) unit: BTreeSet<String>,
}

/// Resolve targets relative to their owning package. Nested test support files
/// select their integration entry points through explicit path and module references.
pub(super) fn targets<'a>(
    root: &Path,
    owner: &str,
    paths: impl Iterator<Item = &'a String>,
) -> Affected {
    let mut selection = Affected::default();
    let directory = format!("{owner}/");
    let mut rust_changed = false;
    for path in paths {
        rust_changed |= path.starts_with("rust/") && path.ends_with(".rs");
        let Some(relative) = path.strip_prefix(&directory) else {
            continue;
        };
        let Some(stem) = Path::new(relative)
            .file_stem()
            .and_then(|stem| stem.to_str())
        else {
            continue;
        };
        if let Some(test) = relative
            .strip_prefix("tests/")
            .filter(|_| relative.ends_with(".rs"))
        {
            let target = test.split_once('/').map_or(stem, |(target, _)| target);
            let tests = root.join(owner).join("tests");
            if tests.join(format!("{target}.rs")).is_file()
                || tests.join(format!("{target}/main.rs")).is_file()
            {
                selection.integration.insert(target.to_owned());
            } else if let Some(source) = included_unit_source(root, owner, path) {
                selection.unit.extend(unit_test_names(&source));
            }
        } else if relative.starts_with("src/") && relative.ends_with(".rs") {
            let changed = root.join(path);
            if let Ok(source) = std::fs::read_to_string(&changed) {
                selection.unit.extend(unit_test_names(&source));
                if let Ok(sibling) =
                    std::fs::read_to_string(changed.with_file_name(format!("{stem}_tests.rs")))
                {
                    selection.unit.extend(unit_test_names(&sibling));
                }
            }
        }
    }
    if rust_changed {
        for (rule_owner, test) in REPOSITORY_RULE_TESTS {
            if rule_owner == owner && root.join(owner).join(format!("tests/{test}.rs")).is_file() {
                selection.integration.insert(test.to_owned());
            }
        }
    }
    selection
}

/// Unit modules can include Rust support files from the package's test directory.
fn included_unit_source(root: &Path, owner: &str, path: &str) -> Option<String> {
    let file = Path::new(path).file_name()?.to_str()?;
    let source = std::fs::read_to_string(root.join(path)).ok()?;
    unit_test_names(&source).next()?;
    let sources = format!("{owner}/src");
    pg_worker_core::git::git(root, &["grep", "-q", "-F", "-e", file, "--", &sources]).ok()?;
    Some(source)
}

/// Extract test names to pass as libtest filters, including tests in path-named modules.
fn unit_test_names(source: &str) -> impl Iterator<Item = String> + '_ {
    source
        .split("fn ")
        .scan(false, |test, section| {
            let previous = *test;
            *test = section.split("#[").skip(1).any(|attr| {
                let kind = attr.split(['(', ']']).next().unwrap_or_default();
                kind.rsplit("::").next() == Some("test")
            });
            let name = section.split('(').next().unwrap_or_default().trim();
            Some(
                (previous
                    && !name.is_empty()
                    && name.chars().all(|ch| ch.is_alphanumeric() || ch == '_'))
                .then(|| name.to_owned()),
            )
        })
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A train-sized diff must find references from both ends of the path list.
    #[test]
    fn train_sized_diff_finds_references_across_batches() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let count = if cfg!(windows) { 1_200 } else { 8_000 };
        let mut changed = (0..count)
            .map(|index| format!("src/{}/{index:04}-{}.rs", "d".repeat(120), "f".repeat(120)))
            .collect::<Vec<_>>();
        changed[0] = "tools/ci_select.py".into();
        changed.push("tools/preflight.py".into());
        let found = references(&root, &changed).unwrap();
        assert_eq!(
            found,
            references(
                &root,
                &["tools/ci_select.py".into(), "tools/preflight.py".into()]
            )
            .unwrap()
        );
        assert!(found.contains("rust/pg-spawnd/tests/toolchain_pin.rs"));
        assert!(found.contains("rust/worker-core/tests/public_scrub.rs"));
    }

    /// A changed Rust file anywhere selects the repository rule tests of the packages that own them.
    #[test]
    fn any_rust_change_includes_the_repository_rule_tests() {
        let dir = tempfile::tempdir().unwrap();
        for (owner, test) in REPOSITORY_RULE_TESTS {
            std::fs::create_dir_all(dir.path().join(owner).join("tests")).unwrap();
            std::fs::write(dir.path().join(owner).join(format!("tests/{test}.rs")), "").unwrap();
        }
        let changed = ["rust/other/src/lib.rs".to_owned()];
        let selected = targets(dir.path(), "rust/worker-core", changed.iter());
        assert_eq!(
            selected.integration.into_iter().collect::<Vec<_>>(),
            ["executable_fixtures"]
        );
        let selected = targets(dir.path(), "rust/pg-hook", changed.iter());
        assert_eq!(
            selected.integration.into_iter().collect::<Vec<_>>(),
            ["unix_header"]
        );
        let docs = ["docs/a.md".to_owned()];
        assert!(targets(dir.path(), "rust/pg-hook", docs.iter())
            .integration
            .is_empty());
    }
}
