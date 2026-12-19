use crate::git::{check_rev, git_bytes, GitError};
use std::path::{Component, Path};
use std::{
    collections::BTreeSet,
    fs,
    io::{self, Read},
};

/// Classify a repository-relative test path and optional source for the keeper job.
fn selects(path: &Path, source: &str) -> bool {
    let mut components = path.components();
    if components.next() != Some(Component::Normal("tests".as_ref())) {
        return false;
    }
    let Some(Component::Normal(name)) = components.next() else {
        return false;
    };
    if name == "contract" {
        return true;
    }
    if components.next().is_some() {
        return false;
    }
    let Some(name) = name.to_str() else {
        return false;
    };
    const EXPLICIT: &[&str] = &[
        "test_projector_ddl.py",
        "test_worker_claim.py",
        "test_claim_parity_dispatch.py",
    ];
    EXPLICIT.contains(&name)
        || name
            .strip_prefix("test_keeper_")
            .and_then(|suffix| suffix.strip_suffix(".py"))
            .is_some_and(|stem| !stem.is_empty())
        || (supports_postgres(source)
            && [
                "keeper_util",
                "door_util",
                "plangraph.keeper",
                "from plangraph import",
            ]
            .iter()
            .any(|word| source.contains(word)))
}

/// Exclude SQLite-only sources from the Postgres fixture suite.
pub fn supports_postgres(source: &str) -> bool {
    !source.contains("sqlite3")
}

/// Read a source already selected by the caller and apply the backend predicate.
pub fn read_postgres_support(mut input: impl Read) -> io::Result<bool> {
    let mut source = String::new();
    input.read_to_string(&mut source)?;
    Ok(supports_postgres(&source))
}

/// Partition the local selector's explicit files without spawning a second CLI.
pub fn selected_files(root: &Path, selected: &[String]) -> io::Result<Vec<String>> {
    let mut keeper = BTreeSet::new();
    for relative in selected {
        let path = Path::new(relative);
        let file = root.join(path);
        if !path.starts_with("tests")
            || path.extension().is_none_or(|ext| ext != "py")
            || path
                .components()
                .any(|component| component == Component::ParentDir)
            || !file.is_file()
        {
            continue;
        }
        if selects(path, "") || selects(path, &fs::read_to_string(file)?) {
            keeper.insert(relative.clone());
        }
    }
    Ok(keeper.into_iter().collect())
}

/// Select the Postgres suite from the requested Git tree.
pub fn inventory(root: &Path, head: &str) -> Result<Vec<String>, GitError> {
    check_rev(head)?;
    let entries = git_bytes(
        root,
        &["ls-tree", "-rz", "--name-only", head, "--", "tests"],
    )?;
    let entries = String::from_utf8_lossy(&entries);
    let mut paths = Vec::new();
    if entries
        .split_terminator('\0')
        .any(|path| path.starts_with("tests/contract/"))
    {
        paths.push("tests/contract".to_owned());
    }
    let top_level = entries.split_terminator('\0').filter(|path| {
        path.strip_prefix("tests/").is_some_and(|name| {
            name.starts_with("test_") && name.ends_with(".py") && !name.contains('/')
        })
    });
    for path in top_level {
        if selects(Path::new(path), "")
            || selects(
                Path::new(path),
                &String::from_utf8_lossy(&git_bytes(root, &["show", &format!("{head}:{path}")])?),
            )
        {
            paths.push(path.to_owned());
        }
    }
    Ok(paths)
}

/// Classify the source supplied by the CLI against the test path.
pub fn read_source(path: &str, mut input: impl Read) -> io::Result<bool> {
    let mut source = String::new();
    input.read_to_string(&mut source)?;
    Ok(selects(Path::new(path), &source))
}

/// A dirty checkout may contain a contract directory that the pinned head lacks.
#[test]
fn postgres_inventory_reads_only_the_requested_tree() {
    let (repo, head) = crate::testutil::repo();
    let contract = repo.path().join("tests/contract");
    fs::create_dir_all(&contract).unwrap();
    fs::write(contract.join("test_new.py"), "").unwrap();
    assert!(inventory(repo.path(), &head).unwrap().is_empty());
    crate::git::git(repo.path(), &["add", "tests"]).unwrap();
    crate::git::git(
        repo.path(),
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-m",
            "Add contract",
        ],
    )
    .unwrap();
    let with_contract = crate::git::git(repo.path(), &["rev-parse", "HEAD"]).unwrap();
    fs::remove_dir_all(contract).unwrap();
    assert_eq!(
        inventory(repo.path(), with_contract.trim()).unwrap(),
        ["tests/contract"]
    );
}

/// A pinned inventory includes explicit and import-derived matches and excludes SQLite-only files.
#[test]
fn postgres_inventory_classifies_committed_files() {
    let (repo, _) = crate::testutil::repo();
    fs::create_dir_all(repo.path().join("tests/contract")).unwrap();
    let files = [
        ("tests/test_keeper_example.py", ""),
        ("tests/contract/test_fixture.py", ""),
        (
            "tests/test_inferred.py",
            "from plangraph.keeper import stores",
        ),
        (
            "tests/test_sqlite.py",
            "import sqlite3\nfrom plangraph.keeper import stores",
        ),
    ];
    for (path, source) in files {
        fs::write(repo.path().join(path), source).unwrap();
    }
    let head = crate::testutil::commit_all(repo.path(), "Add backend fixture sources");
    fs::write(repo.path().join("tests/test_keeper_untracked.py"), "").unwrap();
    assert_eq!(
        inventory(repo.path(), head.trim()).unwrap(),
        [
            "tests/contract",
            "tests/test_inferred.py",
            "tests/test_keeper_example.py",
        ]
    );
}

/// Explicit and import-derived matches go to Postgres once and SQLite-only imports stay local.
#[test]
fn local_postgres_partition_classifies_the_selected_files() {
    let repo = tempfile::tempdir().unwrap();
    fs::create_dir_all(repo.path().join("tests/contract")).unwrap();
    let files = [
        ("tests/test_keeper_example.py", ""),
        ("tests/contract/test_fixture.py", ""),
        (
            "tests/test_inferred.py",
            "from plangraph.keeper import stores",
        ),
        (
            "tests/test_sqlite.py",
            "import sqlite3\nfrom plangraph.keeper import stores",
        ),
    ];
    for (path, source) in files {
        fs::write(repo.path().join(path), source).unwrap();
    }
    let tests = files
        .into_iter()
        .map(|(path, _)| path.to_owned())
        .chain([
            "tests/test_keeper_example.py".into(),
            "tests/test_keeper_missing.py".into(),
        ])
        .collect::<Vec<_>>();
    assert_eq!(
        selected_files(repo.path(), &tests).unwrap(),
        [
            "tests/contract/test_fixture.py",
            "tests/test_inferred.py",
            "tests/test_keeper_example.py",
        ]
    );
}
