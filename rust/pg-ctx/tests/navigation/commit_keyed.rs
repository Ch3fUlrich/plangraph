//! The index is bound to an explicit commit and its auxiliary inputs; syntax artifacts are
//! shared by blob and grammar; both caches evict least recently used entries under a cap.
use super::git;
use serde_json::Value;
use std::path::Path;
use std::process::{Command, Output};

const SYNTAX_CAP: &str = "PG_CTX_SYNTAX_CACHE_BYTES";
const INDEX_CAP: &str = "PG_CTX_INDEX_CACHE_BYTES";

fn run(root: &Path, args: &[&str], env: &[(&str, String)]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_pg-ctx"))
        .current_dir(root)
        .env_remove(SYNTAX_CAP)
        .env_remove(INDEX_CAP)
        .envs(env.iter().map(|(k, v)| (*k, v.as_str())))
        .args(args)
        .output()
        .unwrap()
}

fn ok(root: &Path, args: &[&str], env: &[(&str, String)]) -> Value {
    let output = run(root, args, env);
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn refused(root: &Path, args: &[&str], env: &[(&str, String)]) -> String {
    let output = run(root, args, env);
    assert!(!output.status.success(), "{args:?} was not refused");
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn build(root: &Path, commit: &str, rules: &Path, env: &[(&str, String)]) -> Value {
    let rules = rules.to_str().unwrap();
    ok(
        root,
        &["nav-build", "--commit", commit, "--rules", rules],
        env,
    )
}

fn id(report: &Value) -> &str {
    report["index_identity"].as_str().unwrap()
}

fn parsed(report: &Value) -> u64 {
    report["syntax_parsed"].as_u64().unwrap()
}

fn size(report: &Value) -> u64 {
    std::fs::metadata(report["index"].as_str().unwrap())
        .unwrap()
        .len()
}

fn resolve(root: &Path, commit: &str, index: &str, key: &str) -> Value {
    ok(
        root,
        &["nav", "--commit", commit, "--index", index, key],
        &[],
    )
}

fn commit(root: &Path, message: &str) -> String {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", message]);
    git(root, &["rev-parse", "HEAD"])
}

#[test]
fn linked_writer_can_query_the_published_base_while_its_head_advances() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    git(root, &["init", "-q"]);
    std::fs::write(root.join("code.rs"), "fn at_base() {}\n").unwrap();
    let base = commit(root, "base");
    let run = tempfile::tempdir().unwrap();
    let writer = run.path().join("writer");
    git(
        root,
        &["worktree", "add", "--detach", writer.to_str().unwrap()],
    );
    std::fs::write(writer.join("code.rs"), "fn at_head() {}\n").unwrap();
    commit(&writer, "writer");

    let report = ok(&writer, &["nav-build", "--commit", &base, "--default"], &[]);
    let found = ok(&writer, &["nav", "code.rs::at_base"], &[]);
    assert_eq!(found["index_commit"], report["index_commit"]);
    assert_eq!(found["symbols"][0]["qualified_name"], "at_base");
    assert!(!root.join(".git/pg-ctx-nav.json").exists());
}

#[test]
fn commit_keyed_navigation() {
    let temp = tempfile::tempdir().unwrap();
    let root = &temp.path().join("main");
    std::fs::create_dir(root).unwrap();
    git(root, &["init", "-q", "-b", "main"]);
    std::fs::write(root.join("code.rs"), "fn shared() {}\n").unwrap();
    let main = commit(root, "main");
    git(root, &["checkout", "-qb", "lane"]);
    std::fs::write(root.join("lane.rs"), "fn lane_only() {}\n").unwrap();
    let lane = commit(root, "lane");
    git(root, &["checkout", "-q", "main"]);
    let linked = &temp.path().join("lane-worktree");
    git(
        root,
        &["worktree", "add", "-q", linked.to_str().unwrap(), "lane"],
    );
    // Equal-length rules keep assembled entries of one commit at equal sizes.
    let rules_a = &temp.path().join("rules-a.md");
    let rules_b = &temp.path().join("rules-b.md");
    std::fs::write(rules_a, "# Rules\n## D-1 Alpha\nUse `code.rs::shared`.\n").unwrap();
    std::fs::write(rules_b, "# Rules\n## D-1 Bravo\nUse `code.rs::shared`.\n").unwrap();

    // A symbol only on the lane head resolves in a linked worktree pinned to that head.
    let at_lane = build(linked, "lane", rules_a, &[]);
    assert_eq!(at_lane["index_commit"], lane);
    assert_eq!(parsed(&at_lane), 2);
    let found = resolve(linked, &lane, id(&at_lane), "lane.rs::lane_only");
    assert_eq!(found["symbols"][0]["qualified_name"], "lane_only");
    assert_eq!(found["index_commit"], lane);

    // The same query at main is refused; so are a foreign and an absent index identity.
    let at_main = build(root, &main, rules_a, &[]);
    assert_eq!(
        parsed(&at_main),
        0,
        "code.rs reuses the lane build's artifact"
    );
    let pin = |index: &str, key: &str| {
        refused(
            root,
            &["nav", "--commit", &main, "--index", index, key],
            &[],
        )
    };
    assert!(pin(id(&at_main), "lane.rs::lane_only").contains("unresolved"));
    assert!(pin(id(&at_lane), "code.rs::shared").contains("built for"));
    assert!(pin(&"0".repeat(64), "code.rs::shared").contains("absent"));
    assert!(refused(root, &["nav", "--commit", &main, "code.rs::shared"], &[]).contains("usage"));

    // Changed rules give a different assembled index and parse no file again.
    let main_b = build(root, &main, rules_b, &[]);
    assert_ne!(id(&main_b), id(&at_main));
    assert_eq!(parsed(&main_b), 0);
    assert_eq!(main_b["syntax_reused"], 1);
    let again = build(root, "main", rules_b, &[]);
    assert_eq!(
        (id(&again), again["reused"].as_bool()),
        (id(&main_b), Some(true))
    );

    // Identical bytes under two grammars give two artifacts; a rename in one grammar reuses.
    let twin = "function twin() { return 1; }\n";
    std::fs::write(root.join("same.js"), twin).unwrap();
    std::fs::write(root.join("same.ts"), twin).unwrap();
    std::fs::write(root.join("solo.js"), "function solo() { return 2; }\n").unwrap();
    let c2 = commit(root, "grammars");
    let i2 = build(root, &c2, rules_b, &[]);
    assert_eq!(parsed(&i2), 3);
    git(root, &["mv", "solo.js", "moved.js"]);
    let c3 = commit(root, "rename within a grammar");
    let i3 = build(root, &c3, rules_b, &[]);
    assert_eq!(parsed(&i3), 0);
    assert_eq!(
        resolve(root, &c3, id(&i3), "moved.js::solo")["symbols"][0]["name"],
        "solo"
    );
    git(root, &["mv", "moved.js", "moved.ts"]);
    let c4 = commit(root, "javascript to typescript");
    let i4 = build(root, &c4, rules_b, &[]);
    assert_eq!(parsed(&i4), 1);
    assert_eq!(
        resolve(root, &c4, id(&i4), "moved.ts::solo")["symbols"][0]["name"],
        "solo"
    );

    // An entry larger than the index cap is refused and leaves the cache readable.
    let tiny = [(INDEX_CAP, "1".to_owned())];
    assert!(refused(
        root,
        &[
            "nav-build",
            "--commit",
            &c2,
            "--rules",
            rules_a.to_str().unwrap()
        ],
        &tiny,
    )
    .contains("exceeds"));
    resolve(root, &main, id(&main_b), "code.rs::shared");

    // A hit refreshes recency: past the cap the oldest entries go, the refreshed one stays.
    resolve(root, &main, id(&main_b), "code.rs::shared");
    let i2_size = size(&i2);
    let cap = [(INDEX_CAP, (i2_size + size(&main_b)).to_string())];
    let i2_a = build(root, &c2, rules_a, &cap);
    assert_eq!(size(&i2_a), i2_size);
    // The entry of the same commit with other rules was older than the refreshed one: gone.
    let i2_gone = ["nav", "--commit", &c2, "--index", id(&i2), "same.ts::twin"];
    assert!(refused(root, &i2_gone, &[]).contains("absent"));
    resolve(root, &main, id(&main_b), "code.rs::shared");
    resolve(root, &c2, id(&i2_a), "same.ts::twin");
    for (at, gone) in [(&c4, &i4), (&c3, &i3), (&lane, &at_lane)] {
        let message = refused(
            root,
            &[
                "nav",
                "--commit",
                at,
                "--index",
                id(gone),
                "code.rs::shared",
            ],
            &[],
        );
        assert!(message.contains("absent"), "{message}");
    }
    let rebuilt = build(root, &c4, rules_b, &[]);
    assert_eq!(id(&rebuilt), id(&i4));
    assert_eq!(parsed(&rebuilt), 0);
    resolve(root, &c4, id(&rebuilt), "moved.ts::solo");

    // A syntax cache past its cap evicts its entries; the next build parses and resolves.
    build(root, &c4, rules_a, &[(SYNTAX_CAP, "1".to_owned())]);
    let reparsed = build(root, &c3, rules_a, &[]);
    assert_eq!(parsed(&reparsed), 4);
    resolve(root, &c3, id(&reparsed), "moved.js::solo");
}
