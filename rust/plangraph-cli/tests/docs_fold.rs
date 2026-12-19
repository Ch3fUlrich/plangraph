#![cfg(unix)]

#[path = "../../test_support/python.rs"]
mod test_python;

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_plangraph");
const SCRIPTS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tools");
const FILE_SIZE_CHECKER: &str = include_str!("../../../tools/check_file_size.py");
const SPAWNER_FOLD_CAP: usize = 668;

fn checked(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn git(root: &Path, args: &[&str]) -> String {
    checked(
        Command::new("git")
            .current_dir(root)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
            ])
            .args(args)
            .output()
            .unwrap(),
    )
    .trim_end()
    .to_owned()
}

fn write(root: &Path, path: &str, text: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn commit(root: &Path, message: &str) {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", message]);
}

fn fold(root: &Path, args: &[&str]) -> String {
    checked(
        Command::new(BIN)
            .args(["land-train", "fold-docs", "--repo-dir"])
            .arg(root)
            .args(args)
            .output()
            .unwrap(),
    )
}

#[test]
fn verified_train_writeback_prepares_one_commit_for_two_parts() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir(&repo).unwrap();
    let repo = repo.as_path();
    git(repo, &["init", "-qb", "main"]);
    // Leave room for both fragments regardless of how the live reference grows.
    let reference = "# Spawner\n\nThe spawner runs work for plan items.\n";
    write(repo, "docs/SPAWNER.md", reference);
    write(
        repo,
        "docs/spawner/lowercase.md",
        "Keep this reference page.\n",
    );
    write(repo, "docs/spawner/OLD.md", "Earlier train fragment.\n");
    write(repo, ".filesize-allow", "# fixture allowlist\nsample.txt\n");
    write(repo, "tools/check_file_size.py", FILE_SIZE_CHECKER);
    commit(repo, "base");
    let base = git(repo, &["rev-parse", "HEAD"]);
    let first = "First fragment. ".repeat(24);
    let second = "Second fragment. ".repeat(42);
    for (part, body) in [("ZETA", &second), ("ALPHA", &first)] {
        git(repo, &["switch", "-qc", part, &base]);
        write(repo, &format!("src/{part}.rs"), "pub const PART: u8 = 1;\n");
        write(
            repo,
            &format!("docs/spawner/{part}.md"),
            &format!("## {part}\n\n{}\n", body.trim_end()),
        );
        commit(repo, part);
    }
    git(repo, &["switch", "-qc", "train", &base]);
    for part in ["ZETA", "ALPHA"] {
        git(repo, &["merge", "-q", "--no-ff", "-m", part, part]);
    }
    git(repo, &["switch", "-q", "main"]);
    git(repo, &["merge", "-q", "--no-ff", "-m", "Train", "train"]);
    let merge = git(repo, &["rev-parse", "HEAD"]);
    let train_head = git(repo, &["rev-parse", "train"]);
    let first_head = git(repo, &["rev-parse", "ALPHA"]);
    let second_head = git(repo, &["rev-parse", "ZETA"]);
    git(tmp.path(), &["init", "--bare", "-qb", "main", "origin.git"]);
    git(repo, &["remote", "add", "origin", "../origin.git"]);
    git(repo, &["push", "-q", "origin", "main"]);
    let branch = "land/docs-fold-17";
    let mut settle = test_python::command();
    #[cfg(target_os = "linux")]
    let managed = {
        let mount = tmp.path().join("work-mount");
        let root = mount.join("plangraph/worktrees");
        let bin = tmp.path().join("bin");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir(&bin).unwrap();
        pg_worker_core::executable_test_support::write_executable(
            bin.join("mountpoint"),
            "#!/bin/sh\nexit 0\n",
        );
        let path = std::env::join_paths(
            std::iter::once(bin).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
        )
        .unwrap();
        settle
            .env("PATH", path)
            .env_remove("PLANGRAPH_DISK_MIN_FREE_PERCENT")
            .env(pg_worker_core::work_disks::WORKTREE_MOUNTS, mount)
            .env(pg_worker_core::host_profile::WORKTREE_POLICY, "ordered:0");
        root.join("origin/trains")
    };
    let result = checked(
        settle
            .current_dir(repo)
            .args([
                "-c",
                SETTLE,
                BIN,
                SCRIPTS,
                &base,
                &merge,
                &train_head,
                &first_head,
                &second_head,
            ])
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .output()
            .unwrap(),
    );
    #[cfg(target_os = "linux")]
    {
        assert!(managed.is_dir(), "{managed:?}");
        assert_eq!(fs::read_dir(managed).unwrap().count(), 0);
    }
    assert!(result.contains("folded 2 fragment(s)"), "{result}");
    assert!(result.contains("already prepared"), "{result}");
    assert_eq!(git(repo, &["rev-parse", "HEAD"]), merge);
    assert_eq!(git(repo, &["status", "--porcelain"]), "");
    assert_eq!(git(repo, &["rev-parse", &format!("{branch}^")]), merge);
    let folded = git(repo, &["show", &format!("{branch}:docs/SPAWNER.md")]);
    let expected = format!(
        "{reference}\n<!-- fragment:ALPHA -->\n## ALPHA\n\n{}\n<!-- /fragment:ALPHA -->\n\n<!-- fragment:ZETA -->\n## ZETA\n\n{}\n{}\n<!-- /fragment:ZETA -->",
        first.trim_end(),
        "Second fragment. ".repeat(35).trim_end(),
        "Second fragment. ".repeat(7).trim_end(),
    );
    let folded_suffix = folded
        .strip_prefix(reference)
        .expect("shared prose changed");
    assert_eq!(folded_suffix, expected.strip_prefix(reference).unwrap());
    assert!(folded.lines().count() <= SPAWNER_FOLD_CAP);
    assert_eq!(
        git(repo, &["diff", "--name-status", &merge, branch]),
        "M\tdocs/SPAWNER.md\nD\tdocs/spawner/ALPHA.md\nD\tdocs/spawner/ZETA.md"
    );
    git(repo, &["merge", "-q", "--ff-only", branch]);
    git(repo, &["push", "-q", "origin", "main"]);
    assert_eq!(
        git(tmp.path(), &["--git-dir=origin.git", "rev-parse", "main"]),
        git(repo, &["rev-parse", "HEAD"])
    );
    assert_eq!(
        git(repo, &["rev-list", "--count", &format!("{merge}..main")]),
        "1"
    );
    let measure = fold(repo, &["--measure", &format!("{base}..{merge}")]);
    assert_eq!(measure.lines().count(), 3);
    assert!(measure
        .lines()
        .all(|line| line.contains("0 direct edit(s)")));
    assert_eq!(
        fold(repo, &["--measure", &format!("{merge}..HEAD")])
            .matches("1 direct edit(s)")
            .count(),
        1
    );
    assert_eq!(
        git(repo, &["show", "HEAD:.filesize-allow"]),
        "# fixture allowlist\nsample.txt"
    );
    println!("fixture base={base} merge={merge} writeback={} parts=2 fold_commits=1 spawner_lines={}\n{measure}",
        git(repo, &["rev-parse", "HEAD"]), folded.lines().count());
}

const SETTLE: &str = r#"
import subprocess
import sys
from unittest.mock import patch
sys.stderr = sys.stdout

exe, tools, base, merge, head, first, second = sys.argv[1:]
sys.path.insert(0, tools)
import merge_batch_build as build
import merge_batch_land as land

train = dict(repo='example/repo', pr=17, base=base, head=head, merge=merge,
             abandoned=False, included=[1, 2], open_steps=['evidence'],
             parts=[dict(pr=n, head=sha, items=[]) for n, sha in [(1, first), (2, second)]])
def journal(repo, action, **fields):
    if action == 'show':
        return {'train': train}
    assert action == 'advance' and fields['step'] == 'evidence', (action, fields)
    subprocess.run(['git', 'rev-parse', '--verify', 'refs/heads/land/docs-fold-17'], check=True)

real_run = land.run
calls = []
def run(args, **kwargs):
    assert args[:3] == ['plangraph', 'land-train', 'fold-docs'], args
    calls.append(args)
    return real_run([exe, *args[1:]], **kwargs)

def gh_view(*args):
    assert args[:3] == ('pr', 'view', '17'), args
    return dict(state='MERGED', headRefOid=head, baseRefName='main', mergeCommit={'oid': merge})

with patch.object(land, 'landing_journal', journal), patch.object(land, 'run', run), \
     patch.object(build, 'gh_json', gh_view):
    land.settle_train(train, {})
    land.settle_train(train, {})

assert len(calls) == 2, calls
"#;

#[test]
fn fold_areas_match_both_docs_maps() {
    let tmp = tempfile::tempdir().unwrap();
    git(tmp.path(), &["init", "-qb", "main"]);
    git(tmp.path(), &["commit", "--allow-empty", "-qm", "base"]);
    let stdout = fold(tmp.path(), &["--measure", "HEAD..HEAD"]);
    let refs: Vec<_> = stdout
        .lines()
        .map(|line| line.split_once(':').unwrap().0)
        .collect();
    let expected: Vec<_> = pg_worker_core::writer_docs_map::DOC_AREAS
        .iter()
        .map(|(_, reference)| *reference)
        .collect();
    assert_eq!(refs, expected);
}

#[test]
fn size_cap_keeps_overflow_and_retry_only_removes_the_exact_block() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path();
    git(repo, &["init", "-qb", "main"]);
    write(repo, "tools/check_file_size.py", FILE_SIZE_CHECKER);
    let padding = "Fixture reference line.\n".repeat(655);
    let existing = format!(
        "# Spawner\u{2028}Introduction\n{padding}\n\
         <!-- fragment:ALPHA -->\nAlready folded.\n<!-- /fragment:ALPHA -->\n\n\
         <!-- fragment:BETA -->\nEarlier text.\n<!-- /fragment:BETA -->\n"
    );
    // ZETA adds a blank line and a three-line block. The Unicode separator tips it over the cap.
    assert_eq!(existing.lines().count() + 4, SPAWNER_FOLD_CAP);
    write(repo, "docs/SPAWNER.md", &existing);
    write(repo, "docs/spawner/ALPHA.md", "Already folded.\n");
    write(repo, "docs/spawner/BETA.md", "Different text.\n");
    write(repo, "docs/spawner/ZETA.md", "Needs another block.\n");
    commit(repo, "interrupted fold");
    let kept = format!(
        "kept docs/spawner/BETA.md: docs/SPAWNER.md has a different block for BETA\n\
         kept docs/spawner/ZETA.md: docs/SPAWNER.md would exceed its {SPAWNER_FOLD_CAP}-line cap\n"
    );
    assert_eq!(
        fold(repo, &["--check", "1"]),
        format!("would fold 1 fragment(s)\n{kept}")
    );
    assert_eq!(git(repo, &["status", "--porcelain"]), "");

    assert_eq!(fold(repo, &[]), format!("folded 1 fragment(s)\n{kept}"));
    assert!(!repo.join("docs/spawner/ALPHA.md").exists());
    assert!(repo.join("docs/spawner/ZETA.md").is_file());
    assert_eq!(
        git(repo, &["status", "--porcelain"]),
        " D docs/spawner/ALPHA.md"
    );
    // The fixture repo's file, joined in parts so tools/ci_select.py does not read it as an input of the real checkout.
    assert_eq!(
        fs::read_to_string(repo.join("docs").join("SPAWNER.md")).unwrap(),
        existing
    );
}
