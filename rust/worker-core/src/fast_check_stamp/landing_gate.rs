//! Exact-head evidence for the whole-workspace landing gate.

use super::{bound_tree, fast_check_stamp, receipt_tree, render, text_is_green, Check};
use std::path::{Path, PathBuf};

pub const COMMANDS: &[(&str, &[&str])] = &[
    (
        "gate-fmt",
        &[
            "cargo",
            "fmt",
            "--check",
            "--manifest-path",
            "rust/Cargo.toml",
        ],
    ),
    (
        "gate-clippy",
        &[
            "cargo",
            "clippy",
            "--manifest-path",
            "rust/Cargo.toml",
            "--workspace",
            "--all-targets",
            "--",
            "-D",
            "warnings",
        ],
    ),
    (
        "gate-file-size",
        &[
            "python3",
            "tools/check_file_size.py",
            "--head",
            "HEAD",
            "--doc-headroom",
        ],
    ),
];

/// Keep gate evidence separate from the affected-test receipt of the same commit.
fn path(repo: &Path, head: &str) -> Result<PathBuf, String> {
    fast_check_stamp(repo, head)
        .map(|path| path.with_extension("lane-gate"))
        .map_err(|e| e.to_string())
}

/// Bind an ordered record of the checks and their precise commands to the verified tree.
pub fn publish(repo: &Path, head: &str, tree: &str, checks: &[Check]) -> Result<(), String> {
    let mut text = render(head, checks) + &format!("tree {tree}\n");
    bound_tree(repo, head, &text)?;
    for (label, argv) in COMMANDS {
        if checks.iter().any(|check| check.label == *label) {
            text.push_str(&format!("command {label} {}\n", argv.join(" ")));
        }
    }
    let stamp = path(repo, head)?;
    let parent = stamp.parent().ok_or("landing gate directory missing")?;
    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let mut file = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
    std::io::Write::write_all(&mut file, text.as_bytes()).map_err(|e| e.to_string())?;
    file.persist(stamp).map_err(|e| e.to_string())?;
    Ok(())
}

/// Require all three successful commands and the immutable tree of the landing candidate.
pub fn require_green(repo: &Path, head: &str) -> Result<(), String> {
    let refusal = || {
        format!("landing head {head} requires a green lane gate receipt (run fast-checks --lane --owned-worktree)")
    };
    let text = std::fs::read_to_string(path(repo, head)?).map_err(|_| refusal())?;
    if receipt_tree(&text)?.is_none() || !text_is_green(&text, head) {
        return Err(refusal());
    }
    bound_tree(repo, head, &text)?;
    let labels: Vec<_> = text
        .lines()
        .filter_map(|line| line.strip_prefix("check "))
        .filter_map(|line| line.split_whitespace().next())
        .collect();
    let commands: Vec<_> = text
        .lines()
        .filter_map(|line| line.strip_prefix("command "))
        .collect();
    let expected_labels: Vec<_> = COMMANDS.iter().map(|(label, _)| *label).collect();
    let expected_commands: Vec<_> = COMMANDS
        .iter()
        .map(|(label, argv)| format!("{label} {}", argv.join(" ")))
        .collect();
    if labels != expected_labels || commands != expected_commands {
        return Err(refusal());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Any red or incomplete command sequence refuses the exact landing head.
    #[test]
    fn landing_requires_all_three_successful_gate_commands() {
        let (repo, head) = crate::testutil::repo();
        let root = repo.path();
        let tree = super::super::object_id(root, &format!("{head}^{{tree}}")).unwrap();
        let mut checks: Vec<_> = COMMANDS
            .iter()
            .map(|(label, _)| Check {
                label: (*label).to_owned(),
                rc: 1,
                seconds: 0.0,
            })
            .collect();
        assert!(require_green(root, &head).is_err());
        publish(root, &head, &tree, &checks).unwrap();
        assert!(require_green(root, &head).is_err());
        let stamp = std::fs::read_to_string(path(root, &head).unwrap()).unwrap();
        for (label, _) in COMMANDS {
            assert!(stamp.contains(&format!("check {label} rc=1")));
        }
        checks.iter_mut().for_each(|check| check.rc = 0);
        publish(root, &head, &tree, &checks[..2]).unwrap();
        assert!(require_green(root, &head).is_err());
        publish(root, &head, &tree, &checks).unwrap();
        assert!(require_green(root, &head).is_ok());
    }
}
