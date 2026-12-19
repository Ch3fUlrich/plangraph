use super::fast_checks::Result;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// One crate the fast checks build: its manifest, package name, and whether its own sources
/// changed (fmt and clippy run only on those; tests also run on every dependent).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Package {
    pub(super) manifest: String,
    pub(super) name: String,
    pub(super) lint: bool,
    pub(super) standalone: bool,
}

/// List Cargo manifests without descending into generated targets.
pub(crate) fn manifests(root: &Path, owners: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        if let Ok(kind) = entry.file_type() {
            if kind.is_dir() && entry.file_name() != "target" {
                manifests(&entry.path(), owners);
            } else if kind.is_file() && entry.file_name() == "Cargo.toml" {
                owners.push(entry.path());
            }
        }
    }
}

/// Inputs every crate compiles or lints with: a change tests and lints the whole workspace.
fn workspace_wide(path: &str) -> bool {
    matches!(
        path,
        "rust/Cargo.toml" | "rust/Cargo.lock" | "rust-toolchain.toml"
    ) || path.starts_with("rust/test_support/")
        || path.starts_with("rust/.cargo/")
        || path
            .strip_prefix("rust/")
            .is_some_and(|name| !name.contains('/') && name.ends_with(".toml"))
}

/// Crates whose directory holds a changed path, plus their local reverse dependencies (also
/// across the separate worker workspace). `test_all` tests every crate (a non-Rust input Rust
/// tests read); `lint_all` also lints every crate (an input the selector cannot place). A diff
/// with no path under `rust/` is such a non-Rust input.
pub(super) fn packages(
    root: &Path,
    paths: &[String],
    test_all: bool,
    lint_all: bool,
) -> Result<Vec<Package>> {
    let mut discovered = Vec::new();
    manifests(&root.join("rust"), &mut discovered);
    let discovered = discovered
        .iter()
        .map(|path| {
            path.strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect();
    packages_from(discovered, paths, test_all, lint_all, |path| {
        std::fs::read_to_string(root.join(path)).map_err(|error| error.to_string())
    })
}

/// Select packages using manifests supplied by one checkout or one pinned tree.
pub(crate) fn packages_from(
    mut discovered: Vec<String>,
    paths: &[String],
    test_all: bool,
    lint_all: bool,
    read: impl Fn(&str) -> Result<String>,
) -> Result<Vec<Package>> {
    let read_manifest = |path: &str| -> Result<toml::Value> {
        read(path)
            .and_then(|text| {
                text.parse()
                    .map_err(|error: toml::de::Error| error.to_string())
            })
            .map_err(|error| format!("{path}: {error}"))
    };
    let workspace = read_manifest("rust/Cargo.toml")?;
    let members: Vec<String> = workspace
        .get("workspace")
        .and_then(|ws| ws.get("members"))
        .and_then(toml::Value::as_array)
        .into_iter()
        .flatten()
        .map(|m| format!("rust/{}/Cargo.toml", m.as_str().unwrap_or_default()))
        .collect();
    discovered.sort_by_key(|path| {
        let rank = match Path::new(path)
            .parent()
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
        {
            Some("worker") => 0,
            Some("temporal-spike") => 1,
            _ => 2,
        };
        (rank, path.clone())
    });
    let standalone = discovered
        .into_iter()
        .filter(|manifest| manifest != "rust/Cargo.toml" && !members.contains(manifest));
    let inventory = members
        .iter()
        .cloned()
        .map(|manifest| (manifest, false))
        .chain(standalone.map(|manifest| (manifest, true)))
        .chain(
            workspace
                .get("package")
                .map(|_| ("rust/Cargo.toml".into(), false)),
        );
    let mut crates = Vec::new();
    for (manifest, standalone) in inventory {
        let doc = read_manifest(&manifest)?;
        let Some(package) = doc.get("package") else {
            continue;
        };
        let name = package
            .get("name")
            .and_then(toml::Value::as_str)
            .ok_or("package name missing")?
            .to_string();
        let mut deps = BTreeSet::new();
        let sections = std::iter::once(&doc).chain(
            doc.get("target")
                .and_then(toml::Value::as_table)
                .into_iter()
                .flat_map(|t| t.values()),
        );
        for section in sections {
            for table in ["dependencies", "dev-dependencies", "build-dependencies"] {
                if let Some(entries) = section.get(table).and_then(toml::Value::as_table) {
                    for (key, value) in entries {
                        if value.get("path").is_some() {
                            deps.insert(
                                value
                                    .get("package")
                                    .and_then(toml::Value::as_str)
                                    .unwrap_or(key)
                                    .to_string(),
                            );
                        }
                    }
                }
            }
        }
        crates.push((manifest, name, deps, standalone));
    }
    let wide = paths.iter().any(|p| workspace_wide(p));
    let lint_all = lint_all || wide;
    let test_all = test_all || wide || !paths.iter().any(|p| p.starts_with("rust/"));
    let owners: BTreeSet<_> = paths
        .iter()
        .filter_map(|path| {
            crates
                .iter()
                .map(|(manifest, _, _, _)| manifest.as_str())
                .filter(|manifest| path.starts_with(manifest.trim_end_matches("Cargo.toml")))
                .max_by_key(|manifest| manifest.len())
        })
        .collect();
    let changed = |manifest: &str| owners.contains(manifest);
    let mut selected: BTreeSet<String> = crates
        .iter()
        .filter(|(m, _, _, _)| test_all || changed(m))
        .map(|(_, name, _, _)| name.clone())
        .collect();
    loop {
        let before = selected.len();
        for (_, name, deps, _) in &crates {
            if !deps.is_disjoint(&selected) {
                selected.insert(name.clone());
            }
        }
        if selected.len() == before {
            break;
        }
    }
    Ok(crates
        .iter()
        .filter(|(_, name, _, _)| selected.contains(name))
        .map(|(manifest, name, _, standalone)| Package {
            lint: lint_all || changed(manifest),
            manifest: manifest.clone(),
            name: name.clone(),
            standalone: *standalone,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A workspace of `core`, `app` (depends on core) and `leaf`, plus the worker and spike.
    fn fixture() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let write = |path: &str, text: &str| {
            let file = dir.path().join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
        };
        write(
            "rust/Cargo.toml",
            "[workspace]\nmembers = [\"core\", \"app\", \"leaf\"]\n",
        );
        write("rust/core/Cargo.toml", "[package]\nname = \"core\"\n");
        write(
            "rust/app/Cargo.toml",
            "[package]\nname = \"app\"\n[dependencies]\ncore = { path = \"../core\" }\n",
        );
        write("rust/leaf/Cargo.toml", "[package]\nname = \"leaf\"\n");
        write(
            "rust/worker/Cargo.toml",
            "[package]\nname = \"pg-worker\"\n",
        );
        write(
            "rust/spikes/temporal-spike/Cargo.toml",
            "[package]\nname = \"temporal-spike\"\n",
        );
        dir
    }

    fn pick(paths: &[&str], test_all: bool, lint_all: bool) -> Vec<(String, bool)> {
        let dir = fixture();
        let paths: Vec<String> = paths.iter().map(|p| (*p).to_string()).collect();
        packages(dir.path(), &paths, test_all, lint_all)
            .unwrap()
            .into_iter()
            .map(|p| (p.name, p.lint))
            .collect()
    }

    fn rows(rows: &[(&str, bool)]) -> Vec<(String, bool)> {
        rows.iter().map(|(n, l)| ((*n).to_string(), *l)).collect()
    }

    #[test]
    fn a_crate_change_lints_that_crate_and_tests_its_dependents() {
        assert_eq!(
            pick(&["rust/core/src/lib.rs"], false, false),
            rows(&[("core", true), ("app", false)])
        );
        assert_eq!(
            pick(&["rust/leaf/src/lib.rs"], false, false),
            rows(&[("leaf", true)])
        );
    }

    #[test]
    fn a_non_rust_input_tests_every_crate_and_lints_none() {
        let all = rows(&[
            ("core", false),
            ("app", false),
            ("leaf", false),
            ("pg-worker", false),
            ("temporal-spike", false),
        ]);
        assert_eq!(
            pick(&["src/plangraph/spawner/target.py"], false, false),
            all
        );
        // In a mixed diff only the changed crate is linted.
        let mixed = pick(&["docs/rust-hooks.md", "rust/leaf/src/lib.rs"], true, false);
        assert_eq!(mixed.iter().filter(|(_, lint)| *lint).count(), 1);
        assert_eq!(mixed.len(), 5);
    }

    #[test]
    fn workspace_wide_inputs_lint_and_test_every_crate() {
        for path in [
            "rust/Cargo.lock",
            "rust-toolchain.toml",
            "rust/test_support/python.rs",
            "rust/clippy.toml",
        ] {
            let picked = pick(&[path], false, false);
            assert_eq!(picked.len(), 5, "{path}");
            assert!(picked.iter().all(|(_, lint)| *lint), "{path}");
        }
        assert!(pick(&["README.md"], true, true)
            .iter()
            .all(|(_, lint)| *lint));
    }

    #[test]
    fn a_text_file_under_rust_outside_any_crate_selects_nothing() {
        assert!(pick(&["rust/TLS.md"], false, false).is_empty());
    }
}
