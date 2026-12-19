//! Git under protected inputs: no user, system or repository configuration, fixed merge settings,
//! attributes only from a recorded file. Every merge of a train and every replay goes through here.
use pg_worker_core::{
    work_copies::{Disposable, Owner},
    work_disks::CheckoutKind,
};
use std::path::Path;
use std::process::{Command, Output};

/// The merge strategy and settings are constants of the policy version.
pub const POLICY_VERSION: &str = "land-policy-1";

pub fn git_version() -> Result<String, String> {
    let out = Command::new("git")
        .arg("--version")
        .output()
        .map_err(|e| e.to_string())?;
    String::from_utf8(out.stdout)
        .map(|s| s.trim().to_owned())
        .map_err(|_| "non-UTF8 git version".into())
}

/// A git command in `dir` with an isolated configuration; `attributes` is the recorded attributes file.
pub fn command(dir: &Path, attributes: Option<&Path>) -> Command {
    let mut c = Command::new("git");
    c.current_dir(dir)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", "/nonexistent")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_AUTHOR_NAME", "plangraph-train")
        .env("GIT_AUTHOR_EMAIL", "train@example.invalid")
        .env("GIT_COMMITTER_NAME", "plangraph-train")
        .env("GIT_COMMITTER_EMAIL", "train@example.invalid")
        .env("LC_ALL", "C")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "commit.gpgsign=false",
        ])
        .args([
            "-c",
            "merge.renames=true",
            "-c",
            "merge.conflictStyle=merge",
        ])
        .args(["-c", "core.autocrlf=false", "-c", "core.safecrlf=false"]);
    match attributes {
        Some(path) => c
            .arg("-c")
            .arg(format!("core.attributesFile={}", path.display())),
        None => c.args(["-c", "core.attributesFile=/dev/null"]),
    };
    c
}

pub fn run(dir: &Path, attributes: Option<&Path>, args: &[&str]) -> Result<Output, String> {
    command(dir, attributes)
        .args(args)
        .output()
        .map_err(|e| format!("git {args:?}: {e}"))
}

/// stdout of a git command that must succeed.
pub fn out(dir: &Path, args: &[&str]) -> Result<String, String> {
    Ok(String::from_utf8_lossy(&bytes(dir, args)?)
        .trim()
        .to_owned())
}

pub(super) fn bytes(dir: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let o = run(dir, None, args)?;
    if !o.status.success() {
        return Err(format!(
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&o.stderr).trim()
        ));
    }
    Ok(o.stdout)
}

pub fn is_ancestor(dir: &Path, old: &str, new: &str) -> Result<bool, String> {
    let o = run(dir, None, &["merge-base", "--is-ancestor", old, new])?;
    match o.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(format!(
            "merge-base: {}",
            String::from_utf8_lossy(&o.stderr).trim()
        )),
    }
}

/// Commits of `range` (`a..b`), oldest first.
pub fn commits(dir: &Path, range: &str) -> Result<Vec<String>, String> {
    Ok(out(dir, &["rev-list", "--reverse", range])?
        .lines()
        .map(str::to_owned)
        .collect())
}

/// Check that no other build owns a ref before preparing a fresh train.
pub(super) fn require_absent_ref(repo: &Path, reference: &str) -> Result<(), String> {
    out(repo, &["check-ref-format", reference])?;
    match run(repo, None, &["show-ref", "--verify", "--quiet", reference])?
        .status
        .code()
    {
        Some(1) => Ok(()),
        Some(0) => Err(format!("ref already exists: {reference}")),
        _ => Err(format!("cannot inspect ref {reference}")),
    }
}

/// Atomically reserve a ref whose previous value must be absent.
pub(super) fn create_ref(repo: &Path, reference: &str, commit: &str) -> Result<(), String> {
    out(
        repo,
        &[
            "update-ref",
            reference,
            commit,
            "0000000000000000000000000000000000000000",
        ],
    )
    .map(|_| ())
}

/// Remove a build's hold or branch only while it still points at the owned commit.
pub(super) fn delete_owned_ref(repo: &Path, reference: &str, commit: &str) -> Result<(), String> {
    out(repo, &["update-ref", "-d", reference, commit]).map(|_| ())
}

pub(super) fn replay_diff(
    dir: &Path,
    attributes: Option<&Path>,
    before: &str,
    after: &str,
) -> Result<Vec<u8>, String> {
    let output = run(
        dir,
        attributes,
        &[
            "diff",
            "--binary",
            "--full-index",
            "--no-color",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            before,
            after,
            "--",
        ],
    )?;
    if !output.status.success() {
        return Err(format!(
            "replay: could not read resolution diff from {before} to {after}"
        ));
    }
    Ok(output.stdout)
}

/// The outcome of merging `head` onto the checkout at `dir` with the protected inputs.
pub enum Merged {
    /// A merge commit with this tree and sha.
    Clean {
        tree: String,
        commit: String,
    },
    Conflict {
        tree: String,
    },
}

/// Merges `head` into the detached checkout at `dir` with `--no-ff`; on conflict the merge is aborted.
pub fn merge(
    dir: &Path,
    attributes: Option<&Path>,
    head: &str,
    message: &str,
    date: &str,
) -> Result<Merged, String> {
    merge_with(dir, attributes, head, message, date, |_, _| Ok(false)).map(|(merge, _)| merge)
}

/// Run the protected merge, letting a caller resolve only its explicitly supported paths.
pub(super) fn merge_with(
    dir: &Path,
    attributes: Option<&Path>,
    head: &str,
    message: &str,
    date: &str,
    resolve: impl FnOnce(&Path, &[String]) -> Result<bool, String>,
) -> Result<(Merged, Vec<String>), String> {
    let mut c = command(dir, attributes);
    c.env("GIT_AUTHOR_DATE", date)
        .env("GIT_COMMITTER_DATE", date);
    let o = c
        .args(["merge", "--no-ff", "-s", "ort", "-m", message, head])
        .output()
        .map_err(|e| e.to_string())?;
    if o.status.success() {
        let commit = out(dir, &["rev-parse", "HEAD"])?;
        let tree = out(dir, &["rev-parse", "HEAD^{tree}"])?;
        return Ok((Merged::Clean { tree, commit }, Vec::new()));
    }
    if let Ok(tree) = out(dir, &["rev-parse", "--verify", "AUTO_MERGE^{tree}"]) {
        let attempt = || -> Result<(bool, Vec<String>), String> {
            let paths = bytes(dir, &["diff", "--name-only", "-z", "--diff-filter=U"])?;
            let conflicts: Vec<_> = paths
                .split(|byte| *byte == 0)
                .filter(|path| !path.is_empty())
                .map(|path| String::from_utf8_lossy(path).into_owned())
                .collect();
            if !resolve(dir, &conflicts)? {
                return Ok((false, conflicts));
            }
            let mut commit = command(dir, attributes);
            let result = commit
                .env("GIT_AUTHOR_DATE", date)
                .env("GIT_COMMITTER_DATE", date)
                .args(["commit", "-m", message])
                .output()
                .map_err(|error| error.to_string())?;
            if !result.status.success() {
                return Err(format!(
                    "git commit failed: {}",
                    String::from_utf8_lossy(&result.stderr)
                ));
            }
            Ok((true, conflicts))
        };
        match attempt() {
            Ok((true, conflicts)) => {
                let commit = out(dir, &["rev-parse", "HEAD"])?;
                let tree = out(dir, &["rev-parse", "HEAD^{tree}"])?;
                return Ok((Merged::Clean { tree, commit }, conflicts));
            }
            Ok((false, conflicts)) => {
                out(dir, &["merge", "--abort"])?;
                return Ok((Merged::Conflict { tree }, conflicts));
            }
            Err(error) => {
                return Err(match out(dir, &["merge", "--abort"]) {
                    Ok(_) => error,
                    Err(abort) => format!("{error}; could not abort merge: {abort}"),
                });
            }
        }
    }
    Err(format!(
        "git merge failed: {}",
        String::from_utf8_lossy(&o.stderr).trim()
    ))
}

/// A detached checkout of `commit` in a private shared clone, so the repository's own `info/attributes`
/// and local configuration cannot reach a merge. Objects made here are fetched back with `adopt`.
pub struct Checkout {
    pub(super) dir: Disposable,
    repo: std::path::PathBuf,
}

impl Checkout {
    pub fn new(repo: &Path, commit: &str) -> Result<Checkout, String> {
        // The clone runs inside the scratch directory: a relative repository path would no longer resolve there.
        let source = std::path::absolute(repo)
            .map_err(|e| format!("repository path {}: {e}", repo.display()))?
            .to_string_lossy()
            .into_owned();
        // System attributes would change what the checkout converts; the clone and the checkout read none.
        let step = |dir: &Path, args: &[&str]| -> std::io::Result<()> {
            let o = command(dir, None)
                .env("GIT_ATTR_NOSYSTEM", "1")
                .args(args)
                .output()?;
            if o.status.success() {
                return Ok(());
            }
            Err(std::io::Error::other(format!(
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&o.stderr).trim()
            )))
        };
        let dir = Disposable::create(
            repo,
            Owner {
                kind: CheckoutKind::Trains,
                run_id: None,
                item_keys: &[],
            },
            "train-",
            |dir| {
                let target = dir.to_string_lossy();
                step(
                    dir,
                    &[
                        "clone",
                        "-q",
                        "--shared",
                        "--no-checkout",
                        "--",
                        &source,
                        &target,
                    ],
                )?;
                step(dir, &["checkout", "-q", "--detach", commit])
            },
        )
        .map_err(|error| error.to_string())?;
        Ok(Checkout {
            dir,
            repo: repo.to_owned(),
        })
    }
    pub fn path(&self) -> &Path {
        self.dir.path()
    }
    /// Fetches `commit` (made in this checkout) into the repository under the ref `hold`.
    pub fn adopt(&self, commit: &str, hold: &str) -> Result<(), String> {
        let source = self.dir.path().to_string_lossy().into_owned();
        out(
            &self.repo,
            &["fetch", "-q", &source, &format!("+{commit}:{hold}")],
        )
        .map(|_| ())
    }

    /// Import objects from this checkout and reserve a create-only hold for a complete train.
    pub(super) fn adopt_new(&self, commit: &str, hold: &str) -> Result<(), String> {
        self.adopt_objects(commit)?;
        create_ref(&self.repo, hold, commit)
    }

    /// Transfer objects without publishing a ref or changing FETCH_HEAD.
    pub(super) fn adopt_objects(&self, commit: &str) -> Result<(), String> {
        let source = self.path().to_string_lossy();
        out(
            &self.repo,
            &[
                "fetch",
                "-q",
                "--no-tags",
                "--no-write-fetch-head",
                "--no-auto-maintenance",
                "--",
                &source,
                commit,
            ],
        )
        .map(|_| ())
    }
}
