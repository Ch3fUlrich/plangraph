#![cfg(unix)]

#[path = "support/fast_check_paths.rs"]
mod runtime_paths;

use postgres::{Client, NoTls};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::process::{Command, Output};

const OLD: &str = "1111111111111111111111111111111111111111";
const NEW: &str = "2222222222222222222222222222222222222222";
const UNKNOWN: &str = "3333333333333333333333333333333333333333";
const DROPPED: &str = "4444444444444444444444444444444444444444";
const ZERO: &str = "0000000000000000000000000000000000000000";

/// Run the public administration command with an isolated connection and config.
fn cli(dsn: &str, config: &Path, args: &[&str]) -> Output {
    Command::new(runtime_paths::plangraph_binary())
        .args(["keeper", "commit-remap"])
        .args(args)
        .env("PLANGRAPH_ENV_FILE", config)
        .env("PG_DSN", dsn)
        .output()
        .unwrap()
}

/// Decode a successful command's structured report.
fn report(output: Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

/// Keep a PostgreSQL schema private to the fixture and remove it on exit.
struct Fixture {
    db: Client,
    schema: String,
}

impl Fixture {
    /// Create only the Keeper relations read by the Rust command.
    fn new(dsn: &str, path: &Path) -> Self {
        let fixture_name = format!("{:x}", Sha256::digest(path.as_os_str().as_encoded_bytes()));
        let schema = format!("remap_{}", &fixture_name[..20]);
        let mut db = Client::connect(dsn, NoTls).expect("disposable Keeper DB");
        db.batch_execute(&format!(
            "CREATE SCHEMA {schema};
             SET search_path TO {schema};
             CREATE TABLE items(key text PRIMARY KEY, project text NOT NULL);
             CREATE TABLE evidence(id bigserial PRIMARY KEY, key text NOT NULL, ref text NOT NULL);
             INSERT INTO items VALUES ('demo:ITEM', 'demo'), ('other:ITEM', 'other')"
        ))
        .unwrap();
        Self { db, schema }
    }

    /// Store the original commit reference exactly as the Keeper stores it.
    fn evidence(&mut self, key: &str, sha: &str) {
        self.db
            .execute(
                "INSERT INTO evidence (key, ref) VALUES ($1, $2)",
                &[&key, &json!({"commit": sha}).to_string()],
            )
            .unwrap();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self
            .db
            .batch_execute(&format!("DROP SCHEMA {} CASCADE", self.schema));
    }
}

/// A preview writes nothing, then applying keeps all pairs and the source digest.
#[test]
fn preview_and_import_preserve_the_original_evidence() {
    let Ok(dsn) = std::env::var("PLANGRAPH_TEST_PG_DSN") else {
        eprintln!("SKIP commit remap database fixture: PLANGRAPH_TEST_PG_DSN is unset");
        return;
    };
    let home = tempfile::tempdir().unwrap();
    let mut fixture = Fixture::new(&dsn, home.path());
    let schema = fixture.schema.clone();
    for (key, sha) in [
        ("demo:ITEM", OLD),
        ("demo:ITEM", OLD),
        ("demo:ITEM", UNKNOWN),
        ("demo:ITEM", DROPPED),
        ("other:ITEM", OLD),
    ] {
        fixture.evidence(key, sha);
    }
    let content = format!("old new\n{OLD} {NEW}\n{DROPPED} {ZERO}\n{NEW} {NEW}\n");
    let path = home.path().join("commit-map");
    std::fs::write(&path, &content).unwrap();
    let config = home.path().join("empty.env");
    let args = [
        "load",
        "--schema",
        &schema,
        "--project",
        "demo",
        "--map",
        path.to_str().unwrap(),
    ];
    let preview = report(cli(&dsn, &config, &args));
    assert_eq!(preview["applied"], false);
    assert_eq!(preview["pairs"], 3);
    assert_eq!(preview["mapped_rows"], 2);
    assert_eq!(preview["unmapped"], json!([UNKNOWN, DROPPED]));
    assert!(fixture
        .db
        .query_one("SELECT to_regclass('commit_aliases') IS NULL", &[])
        .unwrap()
        .get::<_, bool>(0));
    let applied = report(cli(
        &dsn,
        &config,
        &[args.as_slice(), &["--apply"]].concat(),
    ));
    let digest = format!("{:x}", Sha256::digest(content.as_bytes()));
    assert_eq!(applied["map_sha256"], digest);
    assert_eq!(applied["inserted"], 3);
    let replay = report(cli(
        &dsn,
        &config,
        &[args.as_slice(), &["--apply"]].concat(),
    ));
    assert_eq!(replay["inserted"], 0);
    let rows = fixture
        .db
        .query(
            "SELECT old_sha, new_sha, map_sha256 FROM commit_aliases
             WHERE project = 'demo' ORDER BY old_sha",
            &[],
        )
        .unwrap();
    assert_eq!(
        rows.iter()
            .map(|r| (
                r.get::<_, &str>(0),
                r.get::<_, &str>(1),
                r.get::<_, &str>(2)
            ))
            .collect::<Vec<_>>(),
        [
            (OLD, NEW, digest.as_str()),
            (NEW, NEW, digest.as_str()),
            (DROPPED, ZERO, digest.as_str())
        ]
    );
    assert_eq!(
        fixture
            .db
            .query_one("SELECT ref FROM evidence WHERE id = 1", &[])
            .unwrap()
            .get::<_, &str>(0),
        json!({"commit": OLD}).to_string()
    );
    let mut resolve = ["resolve", "--schema", &schema, "--project", "demo", OLD];
    assert_eq!(report(cli(&dsn, &config, &resolve))["resolved_sha"], NEW);
    resolve[4] = "other";
    assert_eq!(report(cli(&dsn, &config, &resolve))["resolved_sha"], OLD);

    let apply = [args.as_slice(), &["--apply"]].concat();
    for (map, message) in [
        (
            format!("old new\n{OLD} {UNKNOWN}\n"),
            "conflicting commit aliases",
        ),
        (format!("old new\n{NEW} {OLD}\n"), "commit alias cycle"),
    ] {
        std::fs::write(&path, map).unwrap();
        let refusal = cli(&dsn, &config, &apply);
        assert_eq!(refusal.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&refusal.stderr).contains(message));
    }
    let count: i64 = fixture
        .db
        .query_one("SELECT count(*) FROM commit_aliases", &[])
        .unwrap()
        .get(0);
    assert_eq!(count, 3);
}

/// Ask Git about a disconnected history before and after importing its commit map.
#[test]
fn recorded_evidence_is_an_ancestor_after_a_rehearsed_rewrite() {
    let Ok(dsn) = std::env::var("PLANGRAPH_TEST_PG_DSN") else {
        eprintln!("SKIP commit remap database fixture: PLANGRAPH_TEST_PG_DSN is unset");
        return;
    };
    let home = tempfile::tempdir().unwrap();
    let mut fixture = Fixture::new(&dsn, home.path());
    let config = home.path().join("empty.env");
    let repo = home.path().to_str().unwrap();
    git(home.path(), &["init", "--quiet"]);
    let tree = git(home.path(), &["mktree"]);
    let original = git(home.path(), &["commit-tree", &tree, "-m", "original"]);
    let rewritten = git(home.path(), &["commit-tree", &tree, "-m", "rewritten"]);
    let main = git(
        home.path(),
        &["commit-tree", &tree, "-p", &rewritten, "-m", "tip"],
    );
    fixture.evidence("demo:ITEM", &original);
    let schema = &fixture.schema;
    let ancestry = [
        "after-main",
        "--schema",
        schema,
        "--project",
        "demo",
        "--repo",
        repo,
        &original,
        &main,
    ];
    assert_eq!(report(cli(&dsn, &config, &ancestry))["ancestor"], false);
    let map = home.path().join("commit-map");
    std::fs::write(&map, format!("old new\n{original} {rewritten}\n")).unwrap();
    let imported = report(cli(
        &dsn,
        &config,
        &[
            "load",
            "--schema",
            schema,
            "--project",
            "demo",
            "--map",
            map.to_str().unwrap(),
            "--apply",
        ],
    ));
    assert_eq!(imported["mapped_rows"], 1);
    let after = report(cli(&dsn, &config, &ancestry));
    assert_eq!(after["ancestor"], true);
    assert_eq!(after["resolved_sha"], rewritten);
}

/// Build fixture commits without relying on the host Git identity.
fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(repo)
        .env("GIT_AUTHOR_NAME", "Fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
        .env("GIT_COMMITTER_NAME", "Fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}
