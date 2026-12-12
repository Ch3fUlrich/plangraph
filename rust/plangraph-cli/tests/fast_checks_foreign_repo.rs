#![cfg(unix)]

use pg_worker_core::{
    executable_test_support::write_executable, fast_check_stamp::local_receipt_ref,
    worktree::fast_check_stamp,
};
use std::process::{Command, Output};
use std::{fs, path::PathBuf};

const DECLARATION: &str = ".plangraph/fast-checks";
const SELECTOR: &str = "tools/ci_select.py";
const WARNING: &str = "WARNING: no tools/ci_select.py or .plangraph/fast-checks on the base; only git diff --check ran; the repository's CI judges the pull request";

struct Repo {
    home: tempfile::TempDir,
    root: PathBuf,
}

impl Repo {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("project");
        fs::create_dir_all(root.join(".plangraph")).unwrap();
        fs::create_dir(root.join("tools")).unwrap();
        fs::write(home.path().join("no-cargo"), "regular file\n").unwrap();
        let repo = Self { home, root };
        repo.git(&["init", "-q", "--template="]);
        repo.write("a.txt", "base\n");
        repo
    }

    fn command(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        command
            .current_dir(&self.root)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", self.home.path())
            .env("LC_ALL", "C")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("EMAIL", "fixture@example.test")
            .env("GIT_AUTHOR_NAME", "Fixture")
            .env("GIT_COMMITTER_NAME", "Fixture");
        command
    }

    fn git(&self, args: &[&str]) -> String {
        let output = self.command("git").args(args).output().unwrap();
        assert_exit(&output, 0);
        String::from_utf8(output.stdout).unwrap()
    }

    fn write(&self, path: &str, content: &str) {
        fs::write(self.root.join(path), content).unwrap();
    }

    fn commit(&self, message: &str) -> String {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-qm", message]);
        self.git(&["rev-parse", "HEAD"]).trim_end().into()
    }

    fn cli(&self, args: &[&str]) -> Output {
        // The path resolves as a legacy placement but cannot host a pool.
        let blocked = self.home.path().join("no-cargo/target");
        self.command(env!("CARGO_BIN_EXE_plangraph"))
            .arg("fast-checks")
            .args(args)
            .env("PLANGRAPH_CARGO_TARGET_DIR", blocked)
            .env("PG_FAST_CHECK_SLOT_WAIT_S", "0")
            .env("CARGO_TARGET_DIR", "inherited-target")
            .env("CARGO_INCREMENTAL", "1")
            .env("PG_JAIL_BIN", "inherited-jail")
            .env("ORIGINAL_CHECKOUT", self.root.canonicalize().unwrap())
            .output()
            .unwrap()
    }

    fn owned(&self, base: Option<&str>) -> Output {
        let before = self.git(&["worktree", "list", "--porcelain"]);
        let output = match base {
            Some(base) => self.cli(&["--owned-worktree", "--base", base]),
            None => self.cli(&["--owned-worktree"]),
        };
        assert_eq!(self.git(&["worktree", "list", "--porcelain"]), before);
        output
    }

    fn receipt(&self, output: &Output, head: &str, label: &str, rc: i32) {
        let code = if rc == 0 { 0 } else { 1 };
        assert_exit(output, code);
        let path = fast_check_stamp(&self.root, head).unwrap();
        let receipt = fs::read_to_string(path).expect("owned run must publish a receipt");
        let verdict = if rc == 0 { "green" } else { "red" };
        let mut lines = receipt.lines();
        assert_eq!(lines.next(), Some(format!("head {head}").as_str()));
        assert_eq!(lines.next(), Some(format!("result {verdict}").as_str()));
        let wall = lines
            .next()
            .and_then(|line| line.strip_prefix(&format!("check {label} rc={rc} wall=")))
            .unwrap_or_else(|| panic!("wrong receipt row: {receipt}; {output:?}"));
        let seconds: f64 = wall.parse().unwrap();
        assert!(seconds.is_finite() && seconds >= 0.0);
        let tree = self.git(&["rev-parse", &format!("{head}^{{tree}}")]);
        assert_eq!(lines.next(), Some(format!("tree {}", tree.trim()).as_str()));
        assert!(lines.next().is_none(), "{receipt}");
        let reference = local_receipt_ref(head);
        let blob = self.git(&["show", &format!("{reference}:{head}")]);
        assert_eq!(blob, receipt);
        assert_eq!(self.git(&["rev-list", "--count", &reference]), "1\n");
        assert_exit(&self.cli(&["--stamp-green", head]), code);
    }
}

fn assert_exit(output: &Output, code: i32) {
    assert_eq!(
        output.status.code(),
        Some(code),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn a_repository_without_selector_or_declared_check_plans_one_diff_check_step() {
    let repo = Repo::new();
    repo.commit("base");
    let output = repo.cli(&["--plan", "--base", "HEAD", "--files", "a.txt"]);
    assert_exit(&output, 0);
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!("selector=none\n{WARNING}\ndiff-check: git diff --check HEAD\n")
    );
}

#[test]
fn a_declared_check_on_the_base_is_the_one_step() {
    let repo = Repo::new();
    write_executable(repo.root.join(DECLARATION), "#!/bin/sh\nexit 3\n");
    repo.commit("base");
    let output = repo.cli(&["--plan", "--base", "HEAD"]);
    assert_exit(&output, 0);
    let plan = String::from_utf8(output.stdout).unwrap();
    let path = plan
        .strip_prefix("selector=repository\nrepository-check: ")
        .and_then(|step| step.strip_suffix(" HEAD\n"))
        .filter(|path| !path.contains('\n'))
        .map(std::path::Path::new)
        .unwrap_or_else(|| panic!("expected one repository step: {plan}"));
    assert!(path.is_absolute(), "{plan}");
    assert!(path.ends_with("repository-check"), "{plan}");
}

#[test]
fn an_unresolvable_base_fails_closed_even_with_explicit_plan_files() {
    let repo = Repo::new();
    let head = repo.commit("base");
    let diagnostic = "cannot resolve base missing-base to choose the gate";
    let plan = repo.cli(&["--plan", "--base", "missing-base", "--files", "a.txt"]);
    let owned = repo.owned(Some("missing-base"));
    for output in [&plan, &owned] {
        assert_exit(output, 1);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(diagnostic), "{stderr}");
    }
    repo.receipt(&owned, &head, "fast-checks", 1);
}

#[test]
fn the_plangraph_checkout_keeps_the_selector_plan() {
    let output = Command::new(env!("CARGO_BIN_EXE_plangraph"))
        .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
        .args(["fast-checks", "--plan", "--files", "README.md"])
        .output()
        .unwrap();
    assert_exit(&output, 0);
    let plan = String::from_utf8(output.stdout).unwrap();
    for row in ["pytest=false", "rust=false", "full=false"] {
        assert!(plan.lines().any(|line| line == row), "{plan}");
    }
    for label in ["scrub: ", "file-size: ", "diff-check: "] {
        assert!(plan.lines().any(|line| line.starts_with(label)), "{plan}");
    }
    assert!(!plan.contains("selector="), "{plan}");
}

#[test]
fn an_owned_run_without_a_declared_check_gets_a_green_diff_check_receipt() {
    let repo = Repo::new();
    let base = repo.commit("base");
    repo.git(&["update-ref", "refs/remotes/origin/main", &base]);
    write_executable(repo.root.join(DECLARATION), "#!/bin/sh\nexit 97\n");
    repo.write("a.txt", "clean head\n");
    let head = repo.commit("head-only declaration");
    repo.write("a.txt", "staged whitespace \n");
    repo.git(&["add", "a.txt"]);
    let index = repo.git(&["write-tree"]);
    repo.write("a.txt", "unstaged whitespace \n");
    repo.receipt(&repo.owned(None), &head, "diff-check", 0);
    assert_eq!(repo.git(&["write-tree"]), index);
    let text = fs::read_to_string(repo.root.join("a.txt")).unwrap();
    assert_eq!(text, "unstaged whitespace \n");

    let bad = repo.commit("committed whitespace");
    repo.receipt(&repo.owned(Some(&base)), &bad, "diff-check", 2);
}

#[test]
fn an_owned_run_uses_the_base_declared_check_and_records_its_verdict() {
    let repo = Repo::new();
    repo.write(".gitignore", "/generated\n");
    write_executable(
        repo.root.join(DECLARATION),
        r#"#!/bin/sh
test "$#" = 1 && test "$1" = "$(cat expected-base)" || exit 91
test "$(pwd -P)" != "$ORIGINAL_CHECKOUT" || exit 92
test "${CARGO_TARGET_DIR+x}${CARGO_INCREMENTAL+x}${PG_JAIL_BIN+x}" = "" || exit 93
touch generated || exit 94
exit "$(cat rc)"
"#,
    );
    let common = repo.commit("trusted declaration at merge-base");
    write_executable(repo.root.join(DECLARATION), "#!/bin/sh\nexit 96\n");
    let base = repo.commit("different declaration on divergent base");
    repo.git(&["checkout", "-q", "--detach", &common]);
    repo.write("expected-base", &format!("{base}\n"));
    for rc in [0, 3] {
        repo.write("rc", &format!("{rc}\n"));
        let head = repo.commit("head with check input");
        repo.receipt(&repo.owned(Some(&base)), &head, "repository-check", rc);
        assert!(!repo.root.join("generated").exists());
    }
}

#[test]
fn a_head_cannot_weaken_its_declared_gate() {
    let repo = Repo::new();
    write_executable(repo.root.join(DECLARATION), "#!/bin/sh\nexit 3\n");
    let base = repo.commit("failing declaration");
    write_executable(repo.root.join(DECLARATION), "#!/bin/sh\nexit 0\n");
    let replaced = repo.commit("replace declaration");
    repo.receipt(&repo.owned(Some(&base)), &replaced, "repository-check", 3);
    fs::remove_file(repo.root.join(DECLARATION)).unwrap();
    let deleted = repo.commit("remove declaration");
    repo.receipt(&repo.owned(Some(&base)), &deleted, "repository-check", 3);
}

#[test]
fn deleting_a_base_selector_still_fails_closed() {
    let repo = Repo::new();
    write_executable(repo.root.join(DECLARATION), "#!/bin/sh\nexit 0\n");
    repo.write(SELECTOR, "print('pytest=false')\n");
    let base = repo.commit("selector takes precedence over declaration");
    fs::remove_file(repo.root.join(SELECTOR)).unwrap();
    let head = repo.commit("delete selector");
    let output = repo.owned(Some(&base));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("can't open file"), "{stderr}");
    assert!(stderr.contains(SELECTOR), "{stderr}");
    repo.receipt(&output, &head, "fast-checks", 1);
}

/// A check that edits a tracked source cannot publish a receipt for the original tree.
#[test]
fn an_owned_run_refuses_a_mutated_checkout_before_publishing() {
    let repo = Repo::new();
    write_executable(
        repo.root.join(DECLARATION),
        "#!/bin/sh\nprintf 'mutated\\n' > a.txt\n",
    );
    let head = repo.commit("mutating declaration");
    let output = repo.owned(Some(&head));
    assert_exit(&output, 1);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("FC-REFUSED"), "{stderr}");
    assert!(stderr.contains("a.txt"), "{stderr}");
    assert!(!fast_check_stamp(&repo.root, &head).unwrap().exists());
    assert_eq!(
        fs::read_to_string(repo.root.join("a.txt")).unwrap(),
        "base\n"
    );
}

/// A non-login PATH still uses the primary checkout's pytest-capable virtualenv.
#[test]
fn an_owned_run_finds_the_main_checkout_pytest() {
    let repo = Repo::new();
    let bin = repo.home.path().join("bin");
    fs::create_dir(&bin).unwrap();
    write_executable(
        bin.join("python3"),
        "#!/bin/sh\ncase \"$1\" in -I) exit 1;; tools/ci_select.py) echo 'pytest=true';; esac\n",
    );
    write_executable(bin.join("cargo"), "#!/bin/sh\nexit 0\n");
    repo.write(".gitignore", "/.venv\n");
    repo.write(SELECTOR, "");
    let head = repo.commit("selector fixture");
    let virtualenv = repo.root.join(".venv/bin");
    fs::create_dir_all(&virtualenv).unwrap();
    let mut launch = repo.command(env!("CARGO_BIN_EXE_plangraph"));
    let path = std::env::join_paths(
        std::iter::once(bin.clone())
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    launch
        .args(["fast-checks", "--owned-worktree", "--base", &head])
        .env("PATH", path)
        .env("CARGO_HOME", repo.home.path())
        .env(
            "PLANGRAPH_CARGO_TARGET_DIR",
            repo.home.path().join("target"),
        )
        .env("PLANGRAPH_POOL_SLOTS", "2");
    let missing = launch.output().unwrap();
    assert_exit(&missing, 1);
    let error = String::from_utf8_lossy(&missing.stderr);
    assert!(
        error.contains("pytest") && error.contains("PLANGRAPH_PYTHON"),
        "{error}"
    );
    write_executable(
        virtualenv.join("python"),
        "#!/bin/sh\ncase \"$1\" in tools/affected_tests.py) echo 'venv-selected-pytest';; esac\n",
    );
    let found = launch.output().unwrap();
    assert_exit(&found, 0);
    let stdout = String::from_utf8_lossy(&found.stdout);
    assert!(stdout.contains("venv-selected-pytest"), "{found:?}");
    assert!(
        stdout.contains(&format!(
            "fast-checks Python: {}",
            virtualenv.join("python").display()
        )),
        "{found:?}"
    );
}

/// The size checker examines the committed blob before any Cargo command can start.
#[test]
fn an_oversize_owned_head_is_refused_before_cargo() {
    let repo = Repo::new();
    repo.write(SELECTOR, "print('pytest=false')\n");
    fs::create_dir(repo.root.join("tools/split")).unwrap();
    repo.write("tools/split/scrub_check.py", "");
    repo.write(
        "tools/check_file_size.py",
        include_str!("../../../tools/check_file_size.py"),
    );
    let base = repo.commit("size policy");
    repo.write("large.txt", &"line\n".repeat(1002));
    let head = repo.commit("too many lines");
    repo.write("large.txt", "short checkout edit\n");
    let bin = repo.home.path().join("bin");
    fs::create_dir(&bin).unwrap();
    write_executable(
        bin.join("cargo"),
        "#!/bin/sh\nprintf 'CARGO PROBE\\n' >&2\nexit 94\n",
    );
    let path = std::env::join_paths(
        std::iter::once(bin).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let mut launch = repo.command(env!("CARGO_BIN_EXE_plangraph"));
    launch
        .args(["fast-checks", "--owned-worktree", "--base", &base])
        .env("PATH", path)
        .env("CARGO_HOME", repo.home.path())
        .env(
            "PLANGRAPH_CARGO_TARGET_DIR",
            repo.home.path().join("target"),
        );
    let output = launch.output().unwrap();
    assert_exit(&output, 1);
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("large.txt: 1002 lines > 1000"),
        "{output:?}"
    );
    assert!(
        !String::from_utf8_lossy(&output.stderr).contains("CARGO PROBE"),
        "{output:?}"
    );
    assert!(
        fs::read_to_string(fast_check_stamp(&repo.root, &head).unwrap())
            .unwrap()
            .contains("check file-size rc=1"),
        "{output:?}"
    );
    repo.commit("scope the correction to the oversized file");
    let corrected = launch.output().unwrap();
    assert!(
        String::from_utf8_lossy(&corrected.stderr).contains("CARGO PROBE"),
        "{corrected:?}"
    );
}

/// Lane gate runs every required command, even when independent checks all fail.
#[test]
fn an_owned_lane_gate_names_each_failure_without_starting_tests() {
    let repo = Repo::new();
    repo.write(SELECTOR, "");
    let head = repo.commit("lane gate");
    let bin = repo.home.path().join("bin");
    fs::create_dir(&bin).unwrap();
    write_executable(bin.join("python3"),
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$COMMANDS\"\nprintf 'fixture oversized document\\n'; exit 1\n");
    write_executable(bin.join("cargo"),
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$COMMANDS\"\ncase \"$1\" in fmt) echo 'fixture fmt diff';; clippy) echo 'fixture clippy warning';; *) exit 89;; esac\nexit 1\n");
    let path = std::env::join_paths(
        std::iter::once(bin).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let commands_path = repo.home.path().join("commands");
    let output = repo
        .command(env!("CARGO_BIN_EXE_plangraph"))
        .args(["fast-checks", "--lane", "--owned-worktree", "--base", &head])
        .env("PATH", path)
        .env("COMMANDS", &commands_path)
        .env("CARGO_HOME", repo.home.path())
        .env(
            "PLANGRAPH_CARGO_TARGET_DIR",
            repo.home.path().join("target"),
        )
        .output()
        .unwrap();
    assert_exit(&output, 1);
    let commands = fs::read_to_string(commands_path).unwrap();
    assert_eq!(commands.lines().count(), 3, "{commands}");
    let receipt = fs::read_to_string(
        fast_check_stamp(&repo.root, &head)
            .unwrap()
            .with_extension("lane-gate"),
    )
    .unwrap();
    for (label, argv) in pg_worker_core::fast_check_stamp::landing_gate::COMMANDS {
        assert!(
            receipt.contains(&format!("check {label} rc=1")),
            "{receipt}"
        );
        assert!(
            receipt.contains(&format!("command {label} {}", argv.join(" "))),
            "{receipt}"
        );
    }
    assert!(!fast_check_stamp(&repo.root, &head).unwrap().exists());
}
