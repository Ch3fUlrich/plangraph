//! Verify explicit base-failure claims without changing the lane checkout.
use super::Result;
use pg_worker_core::workspace_resolver::git_command;
use std::collections::BTreeMap;
use std::path::{Component, Path};
use std::process::Command;

pub(crate) fn scrub_test_env(command: &mut Command) {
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

/// Read UTF-8 Git output from an explicit checkout.
pub(crate) fn git(root: &Path, args: &[&str]) -> Result<String> {
    let result = git_command(root)
        .arg("--no-replace-objects")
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

/// Accept a single relative pytest node selector without command options.
pub(super) fn valid_node(node: &str) -> bool {
    let Some((path, test)) = node.split_once("::") else {
        return false;
    };
    !path.starts_with('-')
        && path.ends_with(".py")
        && Path::new(path)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
        && !test.is_empty()
        && !node.chars().any(char::is_control)
}

/// Replay each valid node once and report rejected claims without changing test selection.
pub(super) fn verify(root: &Path, base: &str) -> Result<()> {
    verify_with_warning(root, base, |warning| eprintln!("warning: {warning}"))
}

fn verify_with_warning(root: &Path, base: &str, warn: impl Fn(&str)) -> Result<()> {
    let sha = git(
        root,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{base}^{{commit}}"),
        ],
    )?;
    let sha = sha.trim();
    // Standalone repositories may have an explicit comparison base without origin/main.
    let history_base = git(
        root,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            "refs/remotes/origin/main^{commit}",
        ],
    )
    .unwrap_or_else(|_| sha.to_owned());
    let claims = git(
        root,
        &[
            "log",
            "-z",
            "--format=%H%x00%(trailers:key=Fails-at-Base,only,unfold)",
            &format!("{}..HEAD", history_base.trim()),
        ],
    )?;
    let mut pins = BTreeMap::new();
    let mut nodes: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut fields = claims.split_terminator('\0');
    while let (Some(commit), Some(trailers)) = (fields.next(), fields.next()) {
        for claim in trailers.lines().filter_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.eq_ignore_ascii_case("Fails-at-Base")
                .then_some(value.trim())
        }) {
            let (pin, node) = claim
                .trim()
                .split_once(char::is_whitespace)
                .unwrap_or((claim.trim(), ""));
            let node = node.trim_start();
            if pin.len() != sha.len()
                || !pin.bytes().all(|b| b.is_ascii_hexdigit())
                || !valid_node(node)
            {
                // Debug formatting keeps malformed trailer content on one diagnostic line.
                warn(&format!("Fails-at-Base {commit} {claim:?}: expected a full commit SHA and a pytest node ID"));
                continue;
            }
            let ancestry = pins
                .entry(pin)
                .or_insert_with(|| require_ancestor(root, pin, sha));
            if let Err(error) = ancestry {
                warn(&format!("Fails-at-Base {commit} {node}: {error}"));
                continue;
            }
            nodes.entry(node).or_default().push(commit);
        }
    }
    if nodes.is_empty() {
        return Ok(());
    }
    let checkout = base_checkout(root, sha);
    for (node, commits) in nodes {
        let result = match &checkout {
            Ok(checkout) => replay(checkout.path(), sha, node),
            Err(error) => Err(format!(
                "base {sha} could not be checked out: {}",
                error.trim_end().escape_debug()
            )),
        };
        if let Err(error) = result {
            for commit in commits {
                warn(&format!("Fails-at-Base {commit} {node}: {error}"));
            }
        }
    }
    Ok(())
}

/// Keep the base replay isolated from staged and unstaged changes in the lane.
pub(crate) fn base_checkout(root: &Path, sha: &str) -> Result<tempfile::TempDir> {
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
    Ok(checkout)
}

fn require_ancestor(root: &Path, pin: &str, base: &str) -> Result<()> {
    let kind = git(root, &["cat-file", "-t", pin])
        .map_err(|_| format!("Fails-at-Base {pin} does not name an available commit"))?;
    if kind.trim() != "commit" {
        return Err(format!("Fails-at-Base {pin} does not name a commit"));
    }
    git(root, &["merge-base", "--is-ancestor", pin, base]).map_err(|_| {
        format!("Fails-at-Base {pin} is not an ancestor of integration base {base}")
    })?;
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
    let failure = stdout.lines().find_map(|line| {
        let suffix = line.strip_prefix("FAILED ")?.strip_prefix(node)?;
        if suffix.is_empty() {
            Some("")
        } else {
            suffix.strip_prefix(" - ")
        }
    });
    match (output.status.code(), failure) {
        (Some(0), _) => Err(format!("{node} passed at base {sha}")),
        (Some(1), Some(reason)) if reason.starts_with("[XPASS(strict)]") => {
            Err(format!("{node} had a strict XPASS at base {sha}"))
        }
        (Some(1), Some(_)) => Ok(()),
        _ => Err(format!(
            "could not reproduce failure of {node} at base {sha}"
        )),
    }
}

#[cfg(test)]
#[path = "fast_check_replay_tests.rs"]
mod tests;
