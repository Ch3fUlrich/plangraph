#![cfg(unix)]

#[path = "support/fast_check_paths.rs"]
mod runtime_paths;

use serde_json::Value;
use sha2::{Digest, Sha256};
use std::ffi::OsStr;
use std::path::Path;
use std::process::Command;

const OLD: &str = "1111111111111111111111111111111111111111";
const NEW: &str = "2222222222222222222222222222222222222222";
const MISSING: &str = "3333333333333333333333333333333333333333";

/// A failed map import must report the malformed line before opening the database.
#[test]
fn rejects_a_malformed_filter_repo_map_before_connecting() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("commit-map");
    std::fs::write(&file, format!("old new\n{OLD} invalid\n")).unwrap();
    let output = admin(dir.path())
        .args(["load", "--project", "example", "--file"])
        .arg(file)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("commit-map line 2"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Remove the private schema even if a command or assertion fails.
struct Schema {
    db: postgres::Client,
    name: String,
}

impl Drop for Schema {
    fn drop(&mut self) {
        let _ = self
            .db
            .batch_execute(&format!("DROP SCHEMA IF EXISTS {} CASCADE", self.name));
    }
}

/// Load a map in an isolated keeper schema and retain the original evidence.
#[test]
fn imports_a_digest_and_audits_unmapped_evidence_without_rewriting_rows() {
    let Some(dsn) = std::env::var_os("PLANGRAPH_TEST_PG_DSN") else {
        eprintln!("SKIP commit-map fixture: no PostgreSQL test DSN");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let identity = format!(
        "{:x}",
        Sha256::digest(dir.path().as_os_str().as_encoded_bytes())
    );
    let schema = format!("commit_map_{}", &identity[..20]);
    let db = postgres::Client::connect(dsn.to_str().unwrap(), postgres::NoTls).unwrap();
    let mut cleanup = Schema {
        db,
        name: schema.clone(),
    };
    let db = &mut cleanup.db;
    let mut fixture = db.transaction().unwrap();
    fixture
        .batch_execute(&format!(
            "CREATE SCHEMA {schema};
             CREATE TABLE {schema}.items (key text PRIMARY KEY, project text);
             CREATE TABLE {schema}.evidence (key text, ref text);"
        ))
        .unwrap();
    fixture
        .execute(
            &format!("INSERT INTO {schema}.items VALUES ('example:A', 'example')"),
            &[],
        )
        .unwrap();
    for sha in [OLD, MISSING] {
        fixture
            .execute(
                &format!("INSERT INTO {schema}.evidence VALUES ('example:A', $1)"),
                &[&serde_json::json!({"commit": sha}).to_string()],
            )
            .unwrap();
    }
    fixture.commit().unwrap();
    let file = dir.path().join("commit-map");
    let bytes = format!("old new\n{OLD} {NEW}\n{NEW} {NEW}\n");
    std::fs::write(&file, &bytes).unwrap();
    let load = |dry_run: bool| {
        let mut command = admin(dir.path());
        command
            .env("PG_DSN", &dsn)
            .env("PG_SCHEMA", &schema)
            .args(["load", "--project", "example", "--file"])
            .arg(&file);
        if dry_run {
            command.arg("--dry-run");
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    assert_eq!(load(true)["unmapped_shas"], serde_json::json!([MISSING]));
    let table = format!("{schema}.commit_aliases");
    assert!(db
        .query_one("SELECT to_regclass($1)::text", &[&table])
        .unwrap()
        .get::<_, Option<String>>(0)
        .is_none());
    let digest = format!("{:x}", Sha256::digest(bytes.as_bytes()));
    let report = load(false);
    assert_eq!(report["mapped_evidence_rows"], 1);
    assert_eq!(report["digest"], digest);
    assert_eq!(load(false), report);
    let count: i64 = db
        .query_one(
            &format!("SELECT count(*) FROM {table} WHERE digest = $1"),
            &[&digest],
        )
        .unwrap()
        .get(0);
    assert_eq!(count, 2);
    let evidence: String = db
        .query_one(
            &format!("SELECT ref FROM {schema}.evidence WHERE ref::jsonb->>'commit' = $1"),
            &[&OLD],
        )
        .unwrap()
        .get(0);
    assert_eq!(
        serde_json::from_str::<Value>(&evidence).unwrap()["commit"],
        OLD
    );
    check_rewritten_history(dir.path(), &dsn, &schema, db);
}

/// Rehearse a parent rewrite and compare both former object names after GC.
fn check_rewritten_history(root: &Path, dsn: &OsStr, schema: &str, db: &mut postgres::Client) {
    let repo = root.join("fixture-repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "--initial-branch=main"]);
    let tree = git(&repo, &["write-tree"]);
    let old_base = git(&repo, &["commit-tree", &tree, "-m", "original base"]);
    let old_head = git(
        &repo,
        &["commit-tree", &tree, "-p", &old_base, "-m", "item evidence"],
    );
    db.execute(
        &format!("INSERT INTO {schema}.evidence VALUES ('example:A', $1)"),
        &[&serde_json::json!({"commit": old_head}).to_string()],
    )
    .unwrap();
    let new_base = git(&repo, &["commit-tree", &tree, "-m", "rewritten base"]);
    let new_head = git(
        &repo,
        &["commit-tree", &tree, "-p", &new_base, "-m", "item evidence"],
    );
    git(&repo, &["update-ref", "refs/heads/main", &new_head]);
    git(&repo, &["repack", "-ad", "--no-write-bitmap-index"]);
    // Git 2.43 does not reliably parse calendar years beyond 2099 here.
    git(&repo, &["prune", "--expire=@4102444800"]);
    assert!(!git_command(&repo)
        .args(["cat-file", "-e", &old_head])
        .output()
        .unwrap()
        .status
        .success());

    let file = root.join("rewrite-map");
    std::fs::write(
        &file,
        format!("old new\n{old_base} {new_base}\n{old_head} {new_head}\n"),
    )
    .unwrap();
    let command = || {
        let mut command = admin(root);
        command.env("PG_DSN", dsn).env("PG_SCHEMA", schema);
        command
    };
    let load = |file: &Path, dry_run: bool| {
        let mut child = command();
        child
            .args(["load", "--project", "example", "--file"])
            .arg(file);
        if dry_run {
            child.arg("--dry-run");
        }
        child.output().unwrap()
    };
    let preview = load(&file, true);
    assert!(
        preview.status.success(),
        "{}",
        String::from_utf8_lossy(&preview.stderr)
    );
    let report: Value = serde_json::from_slice(&preview.stdout).unwrap();
    assert_eq!(report["mapped_evidence_rows"], 2);
    assert_eq!(report["unmapped_shas"], serde_json::json!([MISSING]));
    let imported = load(&file, false);
    assert!(
        imported.status.success(),
        "{}",
        String::from_utf8_lossy(&imported.stderr)
    );

    // A conflicting rewrite must leave the usable alias graph unchanged.
    std::fs::write(&file, format!("old new\n{old_base} {new_head}\n")).unwrap();
    let conflict = load(&file, false);
    assert_eq!(conflict.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&conflict.stderr).contains("conflicting commit aliases"));

    let ancestry = command()
        .args(["ancestor", "--project", "example", "--repo"])
        .arg(&repo)
        .args(["--ancestor", &old_base, "--descendant", &old_head])
        .output()
        .unwrap();
    assert!(
        ancestry.status.success(),
        "{}",
        String::from_utf8_lossy(&ancestry.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&ancestry.stdout).unwrap(),
        serde_json::json!({"project": "example", "ancestor": new_base,
                           "descendant": new_head, "is_ancestor": true})
    );
    let schema_evidence = native(root)
        .env("PG_DSN", dsn)
        .env("PG_SCHEMA", schema)
        .args(["land-train", "keeper-schema", "--repo"])
        .arg(&repo)
        .args([
            "--project",
            "example",
            "--base",
            &old_base,
            "--head",
            &old_head,
        ])
        .args(["--pr", "5", "--slug", "owner/example", "--go-statement"])
        .arg(format!("GO #5 GO-HEAD {old_head}; MIGRATION 3"))
        .output()
        .unwrap();
    assert!(
        schema_evidence.status.success(),
        "{}",
        String::from_utf8_lossy(&schema_evidence.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&schema_evidence.stdout).unwrap(),
        serde_json::json!({"keeper_schema": {"base": 0, "head": 0}, "migration": 3})
    );
    let historical: i64 = db
        .query_one(
            &format!("SELECT count(*) FROM {schema}.evidence WHERE ref::jsonb->>'commit' = $1"),
            &[&old_head],
        )
        .unwrap()
        .get(0);
    assert_eq!(historical, 1);
}

/// Build fixture commits without relying on the caller's Git identity.
fn git_command(repo: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .current_dir(repo)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
        .env("GIT_COMMITTER_NAME", "Fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid");
    command
}

/// Return Git's output for a fixture operation that must succeed.
fn git(repo: &Path, args: &[&str]) -> String {
    let output = git_command(repo).args(args).output().unwrap();
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

/// Invoke the native admin command without reading the host's Plangraph configuration.
fn admin(root: &Path) -> Command {
    let mut command = native(root);
    command.args(["keeper", "commit-map"]);
    command
}

/// Invoke the fixture binary with an isolated environment file.
fn native(root: &Path) -> Command {
    let mut command = Command::new(runtime_paths::plangraph_binary());
    command
        .env("PLANGRAPH_ENV_FILE", root.join("empty.env"))
        .env_remove("PG_DSN")
        .env_remove("PG_SCHEMA");
    command
}

/// The DSN-backed test binaries must be included in the fixture archive consumed by CI.
#[test]
fn postgres_archive_carries_both_commit_evidence_test_binaries() {
    let workflow = include_str!("../../../.github/workflows/tests.yml");
    let archive = workflow
        .split_once("  postgres-fixtures:\n")
        .unwrap()
        .1
        .split_once("--archive-file")
        .unwrap()
        .0;
    for binary in ["keeper_commit_map", "keeper_commit_remap"] {
        assert!(archive.contains(&format!("--test {binary}")), "{binary}");
    }
    assert!(archive.contains("cargo nextest archive"));
    let run = workflow
        .split_once("- name: Keeper integration fixture on PostgreSQL")
        .unwrap()
        .1
        .split_once("- name: Spawner integration fixture on PostgreSQL")
        .unwrap()
        .0;
    assert!(run.contains("PLANGRAPH_TEST_PG_DSN="));
    assert!(
        run.contains("kind(test) & (package(plangraph-cli) | binary(=keeper_placement_report))")
    );
}
