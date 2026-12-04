//! Verify explicit base-failure claims without changing the lane checkout.
use super::Result;
use pg_worker_core::workspace_resolver::git_command;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path};
use std::process::Command;

pub(super) fn scrub_test_env(command: &mut Command) {
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy().to_ascii_uppercase();
        if [
            "AUTOOS_CTX_",
            "CLAUDE_",
            "CODEX_",
            "FLEET_",
            "ROUTING_SESSION_",
        ]
        .iter()
        .any(|prefix| name.starts_with(prefix))
            || name.split('_').any(|part| part == "SESSION")
            || matches!(
                name.as_str(),
                "PYTEST_ADDOPTS" | "PYTHONPATH" | "CLASS_SEARCH_BASE"
            )
        {
            command.env_remove(key);
        }
    }
}

fn git(root: &Path, args: &[&str]) -> Result<String> {
    let result = git_command(root)
        .args(args)
        .output()
        .map_err(|e| e.to_string())?;
    if !result.status.success() {
        return Err(format!(
            "{}: {}",
            args[0],
            String::from_utf8_lossy(&result.stderr)
        ));
    }
    String::from_utf8(result.stdout).map_err(|e| e.to_string())
}

fn node_path(node: &str) -> Option<&str> {
    let (path, test) = node.split_once("::")?;
    (!path.starts_with('-')
        && path.ends_with(".py")
        && Path::new(path)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
        && !test.is_empty()
        && !node.chars().any(char::is_control))
    .then_some(path)
}

pub(super) fn verify(root: &Path, base: &str) -> Result<()> {
    let sha = git(
        root,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{base}^{{commit}}"),
        ],
    )?;
    let base = sha.trim();
    let head = git(root, &["rev-parse", "--verify", "HEAD^{commit}"])?;
    let head = head.trim();
    let claims = git(
        root,
        &[
            "log",
            "-z",
            "--format=%H%n%(trailers:key=Fails-at-Base,valueonly,unfold)",
            &format!("{base}..{head}"),
        ],
    )?;
    let mut by_base = BTreeMap::<_, BTreeSet<_>>::new();
    for record in claims.split_terminator('\0') {
        let (commit, trailers) = record
            .split_once('\n')
            .ok_or("could not read commit and Fails-at-Base trailers")?;
        for line in trailers
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
        {
            let (pin, node, path) = line
                .split_once(' ')
                .filter(|(pin, _)| {
                    pin.len() == base.len()
                        && pin.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
                })
                .and_then(|(pin, node)| node_path(node).map(|path| (pin, node, path)))
                .ok_or_else(|| {
                    format!(
                        "invalid Fails-at-Base trailer on {commit} (expected a full commit SHA and a pytest node ID)"
                    )
                })?;
            require_ancestor(root, pin, commit)?;
            require_same_test(root, pin, commit, head, path)?;
            by_base.entry(pin).or_default().insert(node);
        }
    }
    for (pin, nodes) in by_base {
        replay_base(root, pin, nodes)?;
    }
    Ok(())
}

fn require_ancestor(root: &Path, pin: &str, commit: &str) -> Result<()> {
    if pin == commit {
        return Err(format!(
            "invalid Fails-at-Base trailer on {commit}: base {pin} is not a strict ancestor"
        ));
    }
    let output = git_command(root)
        .args(["merge-base", pin, commit])
        .output()
        .map_err(|e| e.to_string())?;
    match output.status.code() {
        Some(0) if String::from_utf8_lossy(&output.stdout).trim() == pin => Ok(()),
        Some(0 | 1) => Err(format!(
            "invalid Fails-at-Base trailer on {commit}: base {pin} is not an ancestor"
        )),
        _ => Err(format!(
            "could not verify Fails-at-Base trailer on {commit} for base {pin}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )),
    }
}

fn require_same_test(root: &Path, pin: &str, commit: &str, head: &str, path: &str) -> Result<()> {
    let entry = |rev| {
        git(
            root,
            &[
                "--literal-pathspecs",
                "ls-tree",
                "--full-tree",
                "-z",
                rev,
                "--",
                path,
            ],
        )
    };
    let pinned = entry(pin)?;
    // A symlink can keep the same blob while the Python file it points to changes.
    if !pinned.starts_with("100644 blob ") && !pinned.starts_with("100755 blob ") {
        return Err(format!(
            "invalid Fails-at-Base trailer on {commit}: test file {path} is not tracked as a regular file at base {pin}"
        ));
    }
    for rev in std::iter::once(commit).chain((head != commit).then_some(head)) {
        if entry(rev)? != pinned {
            return Err(format!(
                "invalid Fails-at-Base trailer on {commit}: test file {path} differs between base {pin} and {rev}"
            ));
        }
    }
    Ok(())
}

fn replay_base(root: &Path, sha: &str, nodes: BTreeSet<&str>) -> Result<()> {
    // Keep generated files from one historical base out of the next replay.
    let checkout = tempfile::tempdir().map_err(|e| e.to_string())?;
    let path = checkout
        .path()
        .to_str()
        .ok_or("base checkout path must be UTF-8")?;
    git(
        root,
        &[
            "clone",
            "--quiet",
            "--shared",
            "--no-checkout",
            "--",
            ".",
            path,
        ],
    )?;
    git(checkout.path(), &["checkout", "--quiet", "--detach", sha])?;
    for node in nodes {
        replay(checkout.path(), sha, node)?;
    }
    Ok(())
}

fn replay(checkout: &Path, sha: &str, node: &str) -> Result<()> {
    let mut command = Command::new("python3");
    command
        .args(["-m", "pytest", "-q", "--color=no", "--", node])
        .current_dir(checkout);
    scrub_test_env(&mut command);
    println!("Fails-at-Base {sha}: python3 -m pytest -q --color=no -- {node:?}");
    let output = command.output().map_err(|e| e.to_string())?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    print!("{stdout}");
    eprint!("{}", String::from_utf8_lossy(&output.stderr));
    match output.status.code() {
        Some(0) => Err(format!("{node} passed at base {sha}")),
        Some(1)
            if stdout.lines().any(|line| {
                line.strip_prefix("FAILED ").is_some_and(|failed| {
                    failed == node
                        || failed
                            .strip_prefix(node)
                            .is_some_and(|rest| rest.starts_with(" - "))
                })
            }) =>
        {
            Ok(())
        }
        _ => Err(format!(
            "could not reproduce failure of {node} at base {sha}"
        )),
    }
}
