//! Shared fixtures for the pg-mainff integration tests; each test binary uses a subset.
#![allow(dead_code)]

use pg_mainff::{
    advance,
    process::{Error, Output, Runner, System},
};
use std::{
    cell::Cell,
    fs,
    path::{Path, PathBuf},
    process::Command,
};
pub struct Fixture {
    pub _temp: tempfile::TempDir,
    pub repo: PathBuf,
    pub state: PathBuf,
    pub loaded: String,
}
pub fn git(repo: &Path, args: &[&str]) -> String {
    let mut command = Command::new("git");
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("GIT_") {
            command.env_remove(key);
        }
    }
    let out = command
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Fixture")
        .env("GIT_COMMITTER_NAME", "Fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().into()
}
pub fn write(repo: &Path, name: &str, source: &str) {
    let path = repo.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, source).unwrap();
}
impl Fixture {
    pub fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-b", "main"]);
        for (path, text) in [
            ("src/plangraph/__init__.py", ""),
            ("src/plangraph/shared.py", "def later():\n    from . import nested\n    from tools import keeper_helper\n    return nested.VALUE\n"),
            ("tools/__init__.py", ""), ("tools/keeper_helper.py", "VALUE = 1\n"),
            ("src/plangraph/nested.py", "VALUE = 1\n"),
            ("src/plangraph/keeper/__init__.py", ""),
            ("src/plangraph/keeper/daemon.py", "from plangraph import shared\n"),
            ("src/plangraph/spawner/unused.py", "VALUE = 1\n"),
        ] { write(&repo, path, text); }
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "loaded"]);
        let loaded = git(&repo, &["rev-parse", "HEAD"]);
        let state = temp.path().join("keeper-loaded.json");
        fs::write(
            &state,
            serde_json::json!({"pid": std::process::id(), "loaded_sha": loaded}).to_string(),
        )
        .unwrap();
        Self {
            _temp: temp,
            repo,
            state,
            loaded,
        }
    }
    pub fn target(&self, path: &str, text: &str) -> String {
        write(&self.repo, path, text);
        git(&self.repo, &["add", "."]);
        git(&self.repo, &["commit", "-m", "target"]);
        let target = git(&self.repo, &["rev-parse", "HEAD"]);
        git(
            &self.repo,
            &["update-ref", "refs/remotes/origin/main", &target],
        );
        git(&self.repo, &["reset", "--hard", &self.loaded]);
        target
    }
    pub fn run(&self) -> (i32, String) {
        advance::main_ff(
            &System,
            &self.repo,
            &self.state,
            false,
            "plangraph-keeper.service",
        )
    }
    pub fn head(&self) -> String {
        git(&self.repo, &["rev-parse", "HEAD"])
    }
}
pub struct Host<'a> {
    pub case: &'a str,
    pub process: i32,
    pub scopes: Cell<u32>,
}
fn output(code: i32, out: &str, err: &str) -> Result<Output, Error> {
    Ok(Output {
        code,
        out: out.into(),
        err: err.into(),
    })
}
impl Runner for Host<'_> {
    fn run(&self, args: &[&str]) -> Result<Output, Error> {
        match args[0] {
            "systemctl" => {
                let user = args.contains(&"--user");
                self.scopes
                    .set(self.scopes.get() | if user { 1 } else { 2 });
                match self.case {
                    "missing-systemctl" => Err(Error::Missing),
                    "timeout" => Err(Error::Timeout),
                    "oserror" => Err(Error::Unavailable),
                    "bus" => output(1, "", "Failed to connect to bus: unavailable"),
                    "system-pid" if !user => output(0, "LoadState=loaded\nMainPID=123\n", ""),
                    "loaded-zero" => output(0, "LoadState=loaded\nMainPID=0\n", ""),
                    "bad-unit" => output(0, "LoadState=loaded\nMainPID=invalid\n", ""),
                    "exit" => output(1, "", "private fixture cause"),
                    _ => output(0, "LoadState=not-found\nMainPID=0\n", ""),
                }
            }
            "ps" | "powershell.exe" => match self.process {
                -1 => Err(Error::Missing),
                -2 => Err(Error::Unavailable),
                -3 => Err(Error::Timeout),
                -4 => output(1, "", "private process failure"),
                -5 => output(0, "bad fixture data", ""),
                pid if pid > 0 => output(
                    0,
                    &format!("{pid} python3 python3 src/plangraph/keeper/daemon.py\n"),
                    "",
                ),
                _ => output(0, "", ""),
            },
            _ => System.run(args),
        }
    }
}
impl Host<'_> {
    pub fn check(&self, f: &Fixture) -> (i32, String) {
        advance::main_ff(self, &f.repo, &f.state, false, "plangraph-keeper.service")
    }
}
