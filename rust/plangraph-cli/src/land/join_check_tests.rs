//! `land-train join-check`: cherry-picks a linear batch onto the train head in a private scratch
//! checkout, runs checks on the combined tree, and never modifies the caller's repository.
use super::build_tests::g;
use super::join_check::{join, run_cli, Checks, EntrySet};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

struct CheckCall {
    base: String,
    head: String,
    tree_files: Vec<String>,
    log_body: String,
}

struct FakeChecks {
    result: Result<(), String>,
    calls: RefCell<Vec<CheckCall>>,
}

impl FakeChecks {
    fn ok() -> Self {
        Self {
            result: Ok(()),
            calls: RefCell::new(Vec::new()),
        }
    }

    fn failing(msg: &str) -> Self {
        Self {
            result: Err(msg.to_owned()),
            calls: RefCell::new(Vec::new()),
        }
    }
}

impl Checks for FakeChecks {
    fn run(&self, checkout: &Path, base: &str, head: &str) -> Result<(), String> {
        let tree_files = g(checkout, &["ls-tree", "-r", "--name-only", head])
            .lines()
            .map(str::to_owned)
            .collect();
        let log_body = g(
            checkout,
            &["log", "--format=%B", &format!("{base}..{head}")],
        );
        self.calls.borrow_mut().push(CheckCall {
            base: base.to_owned(),
            head: head.to_owned(),
            tree_files,
            log_body,
        });
        self.result.clone()
    }
}

struct Fx {
    dir: tempfile::TempDir,
    base: String,
    train: String,
    batch_head: String,
}

impl Fx {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        g(p, &["init", "-q", "-b", "main"]);
        g(p, &["commit", "-q", "--allow-empty", "-m", "base"]);
        let base = g(p, &["rev-parse", "HEAD"]);
        std::fs::write(p.join("a.txt"), "train\n").unwrap();
        g(p, &["add", "-A"]);
        g(p, &["commit", "-q", "-m", "train: add a.txt"]);
        let train = g(p, &["rev-parse", "HEAD"]);
        let c1 = commit_detached(p, &base, "b.txt", "one\n", "batch c1: add b.txt");
        let batch_head = commit_detached(p, &c1, "b.txt", "two\n", "batch c2: edit b.txt");
        g(p, &["checkout", "-q", "main"]);
        Self {
            dir,
            base,
            train,
            batch_head,
        }
    }

    fn p(&self) -> &Path {
        self.dir.path()
    }

    fn refs_snapshot(&self) -> (String, String) {
        (
            g(self.p(), &["for-each-ref"]),
            g(self.p(), &["rev-parse", "main"]),
        )
    }
}

fn commit_detached(dir: &Path, parent: &str, file: &str, content: &str, msg: &str) -> String {
    g(dir, &["checkout", "-q", "--detach", parent]);
    let path = dir.join(file);
    if let Some(parent_dir) = path.parent() {
        std::fs::create_dir_all(parent_dir).unwrap();
    }
    std::fs::write(path, content).unwrap();
    g(dir, &["add", "-A"]);
    g(dir, &["commit", "-q", "-m", msg]);
    let sha = g(dir, &["rev-parse", "HEAD"]);
    g(dir, &["checkout", "-q", "main"]);
    sha
}

#[test]
fn a_clean_batch_joins_and_the_train_head_is_unchanged() {
    let fx = Fx::new();
    let before = fx.refs_snapshot();
    let checks = FakeChecks::ok();
    let joined = join(fx.p(), &fx.train, &fx.base, &fx.batch_head, &checks).unwrap();
    assert_ne!(joined, fx.train);
    assert_eq!(fx.refs_snapshot(), before);
    let calls = checks.calls.borrow();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].base, fx.train);
    assert_eq!(calls[0].head, joined);
    assert_eq!(calls[0].tree_files, ["a.txt", "b.txt"]);
}

#[test]
fn the_joined_commits_carry_no_cherry_pick_marker() {
    let fx = Fx::new();
    let checks = FakeChecks::ok();
    let joined = join(fx.p(), &fx.train, &fx.base, &fx.batch_head, &checks).unwrap();
    let calls = checks.calls.borrow();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].head, joined);
    assert!(calls[0].log_body.contains("batch c1: add b.txt"));
    assert!(calls[0].log_body.contains("batch c2: edit b.txt"));
    assert!(
        !calls[0].log_body.contains("cherry picked from"),
        "{}",
        calls[0].log_body
    );
}

#[test]
fn a_conflicting_batch_is_refused_naming_the_files() {
    let fx = Fx::new();
    let conflict = commit_detached(fx.p(), &fx.base, "a.txt", "batch\n", "conflict a.txt");
    let before = fx.refs_snapshot();
    let checks = FakeChecks::ok();
    let err = join(fx.p(), &fx.train, &fx.base, &conflict, &checks).unwrap_err();
    assert!(
        err.contains("a.txt") && err.contains("conflicts with the train head"),
        "{err}"
    );
    assert_eq!(fx.refs_snapshot(), before);
    assert!(checks.calls.borrow().is_empty());
}

#[test]
fn failing_checks_refuse_the_join_with_their_output() {
    let fx = Fx::new();
    let before = fx.refs_snapshot();
    let checks = FakeChecks::failing("test foo::bar failed");
    let err = join(fx.p(), &fx.train, &fx.base, &fx.batch_head, &checks).unwrap_err();
    assert!(
        err.contains("checks failed") && err.contains("foo::bar"),
        "{err}"
    );
    assert_eq!(fx.refs_snapshot(), before);
}

#[test]
fn an_empty_range_and_a_merge_commit_are_refused() {
    let fx = Fx::new();
    let checks = FakeChecks::ok();
    let err = join(fx.p(), &fx.train, &fx.base, &fx.base, &checks).unwrap_err();
    let empty_range = format!("{}..{}", fx.base, fx.base);
    assert!(
        err.contains("join refused: no commits in") && err.contains(&empty_range),
        "{err}"
    );
    let left = commit_detached(fx.p(), &fx.base, "left.txt", "l\n", "left");
    let right = commit_detached(fx.p(), &fx.base, "right.txt", "r\n", "right");
    g(fx.p(), &["checkout", "-q", "--detach", &left]);
    g(
        fx.p(),
        &["merge", "-q", "--no-ff", "-m", "merge right", &right],
    );
    let merge = g(fx.p(), &["rev-parse", "HEAD"]);
    g(fx.p(), &["checkout", "-q", "main"]);
    let err = join(fx.p(), &fx.train, &fx.base, &merge, &checks).unwrap_err();
    assert_eq!(
        err,
        format!("join refused: {merge} is a merge commit; cherry-pick needs a linear batch")
    );
    assert!(checks.calls.borrow().is_empty());
}

#[test]
fn the_scratch_checkout_is_removed() {
    let fx = Fx::new();
    let remotes_before = g(fx.p(), &["remote"]);
    let checks = FakeChecks::ok();
    join(fx.p(), &fx.train, &fx.base, &fx.batch_head, &checks).unwrap();
    assert!(!fx.p().join(".git/worktrees").exists());
    assert_eq!(g(fx.p(), &["remote"]), remotes_before);
    assert_eq!(g(fx.p(), &["branch", "--show-current"]), "main");
    assert!(g(fx.p(), &["status", "--porcelain"]).is_empty());
}

#[test]
fn run_cli_requires_every_flag() {
    let python = || Command::new("false");
    let all = [
        ("repo", "/tmp/repo"),
        ("train-head", "HEAD"),
        ("batch-base", "HEAD~1"),
        ("batch-head", "HEAD"),
    ];
    for omit in ["repo", "train-head", "batch-base", "batch-head"] {
        let flags: BTreeMap<String, String> = all
            .iter()
            .filter(|(k, _)| *k != omit)
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        let err = run_cli(&flags, &python).unwrap_err();
        assert_eq!(err, format!("join-check: missing --{omit}"));
    }
    let cli_args: Vec<String> = [
        "join-check",
        "--repo",
        "/tmp/repo",
        "--batch-base",
        "HEAD~1",
        "--batch-head",
        "HEAD",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    let err = super::cli::run_inner(Path::new("."), &cli_args, &python).unwrap_err();
    assert_eq!(err, "join-check: missing --train-head");
}

#[test]
fn entry_set_builds_expected_argv() {
    let python = || Command::new("false");
    let entry = EntrySet {
        script: Path::new("/tmp/tools/ci_select.py"),
        python: &python,
    };
    let argv = entry.argv(Path::new("/tmp/checkout"), "train123", "joined456");
    assert_eq!(
        argv,
        [
            "-I",
            "-B",
            "/tmp/tools/ci_select.py",
            "entry-set",
            "--base",
            "train123",
            "--head",
            "joined456",
            "--root",
            "/tmp/checkout",
            "--run",
        ]
    );
}
