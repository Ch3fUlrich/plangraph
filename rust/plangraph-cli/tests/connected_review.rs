//! Exercise the connected-review commands against committed fixtures.
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn git(root: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(root)
        .env("GIT_AUTHOR_NAME", "Fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
        .env("GIT_COMMITTER_NAME", "Fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn commit(root: &Path) -> String {
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "fixture"]);
    git(root, &["rev-parse", "HEAD"])
}

fn cli(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_plangraph"))
        .current_dir(root)
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn vacuity_replays_the_head_test_on_base_production() {
    let checkout = tempfile::tempdir().unwrap();
    let root = checkout.path();
    git(root, &["init", "-q"]);
    fs::write(root.join("implementation.txt"), "old\n").unwrap();
    fs::write(root.join("check.txt"), "old check\n").unwrap();
    let base = commit(root);
    fs::write(root.join("implementation.txt"), "fixed\n").unwrap();
    fs::write(root.join("check.txt"), "head check\n").unwrap();
    let head = commit(root);
    for (compared, path, pattern, code, result) in [
        ("git", "implementation.txt", "fixed", 0, "discriminates"),
        ("git", "check.txt", "head check", 1, "vacuous"),
    ] {
        let output = cli(
            root,
            &[
                "test-vacuity",
                &base,
                &head,
                "check.txt",
                "--",
                compared,
                "grep",
                "-q",
                "--no-index",
                "-F",
                "-e",
                pattern,
                "--",
                path,
            ],
        );
        assert_eq!(output.status.code(), Some(code), "{output:?}");
        let row: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(row["result"], result);
        assert_eq!(row["head"], head);
        assert_eq!(row["base"], base);
    }
    fs::write(root.join("implementation.txt"), "mutated\n").unwrap();
    let mutant = commit(root);
    let mutation = cli(
        root,
        &[
            "test-vacuity",
            "--mutation",
            &mutant,
            &head,
            "check.txt",
            "--",
            "git",
            "grep",
            "-q",
            "--no-index",
            "-F",
            "-e",
            "fixed",
            "--",
            "implementation.txt",
        ],
    );
    assert!(mutation.status.success(), "{mutation:?}");
    let row: serde_json::Value = serde_json::from_slice(&mutation.stdout).unwrap();
    assert_eq!(row["mutation"], true);
    assert_eq!(row["result"], "discriminates");
    assert_eq!(git(root, &["status", "--porcelain"]), "");
}

#[test]
fn review_pack_requires_an_exact_semantic_index() {
    let checkout = tempfile::tempdir().unwrap();
    let root = checkout.path();
    git(root, &["init", "-q"]);
    fs::create_dir(root.join("properties")).unwrap();
    fs::write(root.join("code.rs"), "fn run() {}\n").unwrap();
    fs::write(
        root.join("properties/demo.toml"),
        "entry_points = [\"code.rs::run\"]\n",
    )
    .unwrap();
    let head = commit(root);
    let output = cli(
        root,
        &["review-pack", &head, &"a".repeat(64), "demo", "code.rs"],
    );
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("navigation index"),
        "{output:?}"
    );
}

#[test]
fn pack_slices_callers_callees_entry_points_and_properties_at_pinned_head() {
    use scip::types::{Document, Index, Occurrence};

    let checkout = tempfile::tempdir().unwrap();
    let root = checkout.path();
    git(root, &["init", "-q"]);
    fs::create_dir(root.join("properties")).unwrap();
    let property = "ä".repeat(55_000);
    fs::write(
        root.join("properties/demo.toml"),
        format!("entry_points = [\"two.rs:1\"]\ninvariants = [\"a{property}\", \"b{property}\", \"c{property}\"]\n"),
    )
    .unwrap();

    let mut documents = Vec::new();
    for (caller, callee) in [
        ("three", "two"),
        ("two", "one"),
        ("one", "seed"),
        ("seed", "out"),
        ("out", "beyond"),
        ("beyond", ""),
    ] {
        let relative_path = format!("{caller}.rs");
        fs::write(
            root.join(&relative_path),
            format!("fn {caller}() {{ {callee}(); }}\n"),
        )
        .unwrap();
        let symbol = |name: &str| format!("scip-rust cargo demo 0.1.0 {name}().");
        let call_column = i32::try_from(caller.len()).unwrap() + 8;
        let mut occurrences = vec![Occurrence {
            symbol: symbol(caller),
            range: vec![0, 3, i32::try_from(caller.len()).unwrap() + 3],
            symbol_roles: 1,
            ..Occurrence::default()
        }];
        if !callee.is_empty() {
            occurrences.push(Occurrence {
                symbol: symbol(callee),
                range: vec![
                    0,
                    call_column,
                    call_column + i32::try_from(callee.len()).unwrap(),
                ],
                ..Occurrence::default()
            });
        }
        documents.push(Document {
            relative_path,
            occurrences,
            position_encoding: protobuf::EnumOrUnknown::from_i32(1),
            ..Document::default()
        });
    }
    let head = commit(root);
    let scip = root.join("fixture.scip");
    scip::write_message_to_file(
        &scip,
        Index {
            documents,
            ..Index::default()
        },
    )
    .unwrap();
    let report = pg_ctx::nav::build(
        root,
        &pg_ctx::nav::BuildOptions {
            commit: Some(head.clone()),
            scip: vec![pg_ctx::nav::ScipInput {
                file: scip,
                prefix: String::new(),
            }],
            ..Default::default()
        },
    )
    .unwrap();
    fs::write(root.join("properties/demo.toml"), "uncommitted").unwrap();
    let output = cli(
        root,
        &[
            "review-pack",
            &head,
            &report.index_identity,
            "demo",
            "seed.rs",
        ],
    );
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    let mut rows = Vec::new();
    for line in stdout.lines() {
        assert!(line.len() < 256 * 1024);
        let slice: serde_json::Value = serde_json::from_str(line).unwrap();
        assert_eq!(slice["head"], head);
        rows.extend(slice["rows"].as_array().unwrap().iter().cloned());
    }
    assert!(stdout.lines().count() > 1);
    assert!(rows
        .iter()
        .any(|row| row["kind"] == "entry_point" && row["text"] == "two.rs:1"));
    assert_eq!(
        rows.iter().filter(|row| row["kind"] == "property").count(),
        3
    );
    let connections: Vec<_> = rows
        .iter()
        .filter(|row| row["connection"].is_object())
        .map(|row| {
            (
                row["kind"].as_str().unwrap(),
                row["connection"]["distance"].as_u64().unwrap(),
                row["connection"]["caller"]["name"].as_str().unwrap(),
                row["connection"]["callee"]["name"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        connections,
        [
            ("callee", 1, "seed", "out"),
            ("caller", 1, "one", "seed"),
            ("caller", 2, "two", "one")
        ]
    );
}
