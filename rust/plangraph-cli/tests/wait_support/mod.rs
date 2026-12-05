//! The fake `gh` and the `plangraph wait` runner shared by the wait test binaries (unix only).
#![allow(dead_code)]
use std::{fs, path::Path, process::Command};

/// A `gh` that answers `run list`, `api` (branch tip; REST runs, jobs and check runs from
/// `rest-runs.json`, `jobs.json` and `checks.json` when present) and `pr view` and fails on anything
/// else, logging every call. Like gh 2.45 it refuses the `attempt` field of `run list`; a
/// `run-list-mode` file makes `run list` fail `always` or on every `alternate` call.
pub fn fake_gh(dir: &Path, runs: &str) -> std::path::PathBuf {
    let bin = dir.join("bin");
    fs::create_dir_all(&bin).unwrap();
    fs::write(dir.join("runs.json"), runs).unwrap();
    fs::write(dir.join("tip"), "abc\n").unwrap();
    fs::write(dir.join("comments.json"), r#"{"comments":[]}"#).unwrap();
    let script = format!(
        "#!/bin/sh\necho \"$@\" >> {log}\ncase \"$1 $2\" in\n  \"run list\") case \"$*\" in *attempt*) echo 'Unknown JSON field: \"attempt\"' >&2; exit 1 ;; esac\n    if [ -f {mode} ]; then n=$(($(cat {count} 2>/dev/null || echo 0) + 1)); echo $n > {count}\n      case \"$(cat {mode})\" in always) echo 'HTTP 502: Bad Gateway' >&2; exit 1 ;; alternate) [ $((n % 2)) = 1 ] && {{ echo 'HTTP 502: Bad Gateway' >&2; exit 1; }} ;; esac\n    fi\n    [ -f {delay} ] && sleep $(cat {delay}); cat {runs} ;;\n  api\\ *) case \"$2\" in *check-runs*) [ -f {checks} ] && cat {checks} || exit 9 ;; */jobs*) [ -f {jobs} ] && cat {jobs} || exit 9 ;; *actions/workflows/*) [ -f {rest} ] && cat {rest} || exit 9 ;; *) cat {tip} ;; esac ;;\n  \"pr view\") case \"$*\" in *comments*) cat {comments} ;; *) echo '{{\"headRefName\":\"lane/x\",\"headRefOid\":\"abc\"}}' ;; esac ;;\n  *) exit 9 ;;\nesac\n",
        log = dir.join("gh.log").display(),
        runs = dir.join("runs.json").display(),
        delay = dir.join("delay").display(),
        mode = dir.join("run-list-mode").display(),
        count = dir.join("run-list-count").display(),
        checks = dir.join("checks.json").display(),
        jobs = dir.join("jobs.json").display(),
        rest = dir.join("rest-runs.json").display(),
        tip = dir.join("tip").display(),
        comments = dir.join("comments.json").display()
    );
    pg_worker_core::executable_test_support::write_executable(bin.join("gh"), script);
    bin
}

/// The `plangraph wait` command with the fake `gh` first on PATH.
pub fn wait_command(dir: &Path, bin: &Path, args: &[&str]) -> Command {
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let mut command = Command::new(env!("CARGO_BIN_EXE_plangraph"));
    command
        .arg("wait")
        .args(args)
        .env("PATH", path)
        .env("CLAUDE_JOB_DIR", dir.join("job"));
    command
}

pub fn wait(dir: &Path, bin: &Path, args: &[&str]) -> std::process::Output {
    wait_command(dir, bin, args).output().unwrap()
}
