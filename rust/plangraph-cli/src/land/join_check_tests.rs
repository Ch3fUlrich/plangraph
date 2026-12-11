//! `land-train join-check`: cherry-picks a linear batch onto the train head in a private scratch
//! checkout, runs checks on the combined tree, and never modifies the caller's repository.
use super::build_tests::g;
use super::join_check::{join, run_cli, Checks, EntrySet};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

struct CheckCall {
    checkout_dir: PathBuf,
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
        assert!(checkout.exists());
        let tree_files = g(checkout, &["ls-tree", "-r", "--name-only", head])
            .lines()
            .map(str::to_owned)
            .collect();
        let log_body = g(
            checkout,
            &["log", "--format=%B", &format!("{base}..{head}")],
        );
        self.calls.borrow_mut().push(CheckCall {
            checkout_dir: checkout.to_path_buf(),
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
        let train = commit_file(p, "a.txt", "train\n", "train: add a.txt");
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

fn commit_file(dir: &Path, file: &str, content: &str, msg: &str) -> String {
    let path = dir.join(file);
    if let Some(parent_dir) = path.parent() {
        std::fs::create_dir_all(parent_dir).unwrap();
    }
    std::fs::write(path, content).unwrap();
    g(dir, &["add", "-A"]);
    g(dir, &["commit", "-q", "-m", msg]);
    g(dir, &["rev-parse", "HEAD"])
}

fn commit_detached(dir: &Path, parent: &str, file: &str, content: &str, msg: &str) -> String {
    g(dir, &["checkout", "-q", "--detach", parent]);
    let sha = commit_file(dir, file, content, msg);
    g(dir, &["checkout", "-q", "main"]);
    sha
}

#[test]
fn a_joined_check_preserves_the_failed_path_printed_to_stdout() {
    let output = crate::base_fresh::python_command(None)
        .args([
            "-c",
            "import sys; print('ERROR tests/test_hooks_prepush.py'); \
             print('fast-checks: pytest failed', file=sys.stderr); sys.exit(1)",
        ])
        .output()
        .unwrap();
    let failure = super::join_check::check_output(output).unwrap_err();
    assert!(
        failure.contains("ERROR tests/test_hooks_prepush.py"),
        "{failure}"
    );
    assert!(failure.contains("fast-checks: pytest failed"), "{failure}");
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
    let joined = join(fx.p(), &fx.train, &fx.base, &fx.batch_head, &checks).unwrap();
    let calls = checks.calls.borrow();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].head, joined);
    assert_ne!(calls[0].checkout_dir, fx.p());
    assert!(!calls[0].checkout_dir.exists());
    assert_eq!(g(fx.p(), &["remote"]), remotes_before);
    assert_eq!(g(fx.p(), &["branch", "--show-current"]), "main");
    assert!(g(fx.p(), &["status", "--porcelain"]).is_empty());
}

#[test]
fn an_already_applied_and_empty_commit_are_dropped() {
    let fx = Fx::new();
    let train = commit_file(fx.p(), "dup.txt", "dup\n", "train: add dup.txt");
    let c1 = commit_detached(fx.p(), &fx.base, "dup.txt", "dup\n", "batch: dup");
    g(fx.p(), &["checkout", "-q", "--detach", &c1]);
    g(
        fx.p(),
        &["commit", "-q", "--allow-empty", "-m", "batch: empty"],
    );
    let c2 = g(fx.p(), &["rev-parse", "HEAD"]);
    g(fx.p(), &["checkout", "-q", "main"]);
    let c3 = commit_detached(fx.p(), &c2, "b.txt", "two\n", "batch: add b.txt");
    let before = fx.refs_snapshot();
    let checks = FakeChecks::ok();
    let joined = join(fx.p(), &train, &fx.base, &c3, &checks).unwrap();
    assert_ne!(joined, train);
    let all_empty = join(fx.p(), &train, &fx.base, &c2, &checks).unwrap();
    assert_eq!(all_empty, train);
    assert_eq!(fx.refs_snapshot(), before);
    let calls = checks.calls.borrow();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].tree_files, ["a.txt", "b.txt", "dup.txt"]);
    assert!(calls[0].log_body.contains("batch: add b.txt"));
    assert!(!calls[0].log_body.contains("batch: dup"));
    assert!(!calls[0].log_body.contains("batch: empty"));
}

fn cli_flags(repo: &Path, th: &str, bb: &str, bh: &str) -> BTreeMap<String, String> {
    [
        ("repo", repo.to_str().unwrap()),
        ("train-head", th),
        ("batch-base", bb),
        ("batch-head", bh),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .collect()
}

#[test]
fn run_cli_requires_every_flag() {
    let python = || Command::new("false");
    let all = cli_flags(Path::new("/tmp/repo"), "HEAD", "HEAD~1", "HEAD");
    for omit in ["repo", "train-head", "batch-base", "batch-head"] {
        let mut flags = all.clone();
        flags.remove(omit);
        assert_eq!(
            run_cli(&flags, &python).unwrap_err(),
            format!("join-check: missing --{omit}")
        );
    }
    let bad_args: Vec<String> = "join-check --repo /tmp/repo --batch-base HEAD~1 --batch-head HEAD"
        .split(' ')
        .map(str::to_owned)
        .collect();
    assert_eq!(
        super::cli::run_inner(Path::new("."), &bad_args, &python).unwrap_err(),
        "join-check: missing --train-head"
    );
    let fx = Fx::new();
    let bad = cli_flags(fx.p(), "nonexistent-ref", &fx.base, &fx.batch_head);
    let err = run_cli(&bad, &python).unwrap_err();
    assert!(
        err.starts_with("join-check:") && !err.contains("cut-check:"),
        "{err}"
    );
}

#[test]
fn run_cli_uses_train_head_script_pins_env_and_propagates_failure() {
    let fx = Fx::new();
    let ok_script = concat!(
        "import json, os, sys\n",
        "log = {\n",
        " 'argv': sys.argv[1:], 'cwd': os.getcwd(), 'script': os.path.abspath(__file__),\n",
        " 'same_cwd': os.path.samefile(os.getcwd(), sys.argv[sys.argv.index('--root') + 1]),\n",
        " 'env': {k: os.environ.get(k) for k in [\n",
        "  'GIT_CONFIG_GLOBAL', 'GIT_CONFIG_SYSTEM', 'GIT_CONFIG_NOSYSTEM',\n",
        "  'GIT_ATTR_NOSYSTEM', 'GIT_NO_REPLACE_OBJECTS', 'GIT_DIR', 'GITHUB_EVENT_PATH']},\n",
        "}\n",
        "open(os.environ['JOIN_CHECK_TEST_LOG'], 'w').write(json.dumps(log))\n",
    );
    let train_ok = commit_file(fx.p(), "tools/ci_select.py", ok_script, "train: ci_select");
    let c1 = commit_detached(
        fx.p(),
        &train_ok,
        "tools/ci_select.py",
        "import sys; print('BATCH-SCRIPT-RAN'); sys.exit(9)\n",
        "batch: tamper ci_select",
    );
    let c2 = commit_detached(fx.p(), &c1, "c.txt", "three\n", "batch: add c.txt");
    let log_dir = tempfile::tempdir().unwrap();
    let log_path = log_dir.path().join("entry.json");
    let python = || {
        let mut cmd = crate::base_fresh::python_command(None);
        cmd.env("JOIN_CHECK_TEST_LOG", &log_path)
            .env("GIT_DIR", "/bogus-git-dir")
            .env("GITHUB_EVENT_PATH", "/bogus-event");
        cmd
    };
    let out = run_cli(&cli_flags(fx.p(), &train_ok, &train_ok, &c2), &python).unwrap();
    assert_eq!(out.len(), 1);
    assert!(
        out[0].starts_with(&format!(
            "join ok: 2 commits checked on {}, ",
            &train_ok[..12]
        )) && out[0].contains("not retained"),
        "{}",
        out[0]
    );
    let rec: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&log_path).unwrap()).unwrap();
    let argv: Vec<&str> = rec["argv"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(argv[..4], ["entry-set", "--base", &train_ok, "--head"]);
    assert_ne!(argv[4], train_ok);
    assert_eq!(
        (argv[5], argv[7], rec["same_cwd"].as_bool()),
        ("--root", "--run", Some(true))
    );
    for (k, v) in [
        ("GIT_CONFIG_GLOBAL", Some("/dev/null")),
        ("GIT_CONFIG_SYSTEM", Some("/dev/null")),
        ("GIT_CONFIG_NOSYSTEM", Some("1")),
        ("GIT_ATTR_NOSYSTEM", Some("1")),
        ("GIT_NO_REPLACE_OBJECTS", Some("1")),
        ("GIT_DIR", None),
        ("GITHUB_EVENT_PATH", None),
    ] {
        assert_eq!(rec["env"][k].as_str(), v, "{k}");
    }
    let checkout_dir = PathBuf::from(rec["cwd"].as_str().unwrap());
    let script_root = Path::new(rec["script"].as_str().unwrap())
        .ancestors()
        .nth(2)
        .unwrap();
    assert!(!checkout_dir.exists() && !script_root.exists());
    assert!(checkout_dir.as_path() != fx.p() && script_root != fx.p());
    let fail_script = concat!(
        "import sys\n",
        "for i in range(1, 46): print(f'out-{i:02d}')\n",
        "print('err-last', file=sys.stderr)\n",
        "sys.exit(1)\n",
    );
    let train_fail = commit_file(fx.p(), "tools/ci_select.py", fail_script, "train: fail");
    let c_fail = commit_detached(fx.p(), &train_fail, "d.txt", "four\n", "batch: add d.txt");
    let err = run_cli(
        &cli_flags(fx.p(), &train_fail, &train_fail, &c_fail),
        &python,
    )
    .unwrap_err();
    assert!(
        err.contains("checks failed")
            && err.contains("err-last")
            && err.contains("out-45")
            && err.contains("out-07")
            && !err.contains("out-01"),
        "{err}"
    );
    let err = run_cli(&cli_flags(fx.p(), &fx.base, &fx.base, &c1), &python).unwrap_err();
    assert!(err.contains("tools/ci_select.py not found"), "{err}");
}

#[test]
fn entry_set_builds_expected_argv() {
    let python = || Command::new("false");
    let entry = EntrySet {
        script: Path::new("/tmp/tools/ci_select.py"),
        python: &python,
    };
    let argv = entry.argv(Path::new("/tmp/checkout"), "train123", "joined456");
    let want: Vec<&str> = "-I -B /tmp/tools/ci_select.py entry-set --base train123 --head joined456 --root /tmp/checkout --run"
        .split(' ')
        .collect();
    assert_eq!(argv, want);
}
