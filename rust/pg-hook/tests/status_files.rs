#![cfg(unix)]
//! Exercise the every-PR gate and repository ignore rules through real Git diffs.
#[cfg(test)]
#[path = "../../test_support/python.rs"]
mod test_python;

use std::path::Path;
use std::process::Output;

fn git(root: &Path, args: &[&str]) -> Output {
    pg_worker_core::git_test_support::command(root)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .output()
        .unwrap()
}

#[test]
fn ignored_notes_and_forced_or_renamed_additions() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for (name, rename) in [
        ("STATUS-x.txt", false),
        ("nested/STATUS-x.txt", false),
        ("nested/STATUS-renamed.txt", true),
        ("nested/STATUS-line\nbreak.txt", false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert!(git(root, &["init", "-b", "main"]).status.success());
        assert!(git(root, &["config", "core.hooksPath", "/dev/null"])
            .status
            .success());
        std::fs::copy(source.join(".gitignore"), root.join(".gitignore")).unwrap();
        std::fs::write(root.join("ordinary.txt"), "existing file\n").unwrap();
        assert!(git(root, &["add", "."]).status.success());
        assert!(git(root, &["commit", "-m", "base"]).status.success());
        assert!(git(root, &["branch", "base"]).status.success());
        std::fs::create_dir(root.join("nested")).unwrap();
        std::fs::write(root.join(name), "existing file\n").unwrap();
        let status = git(root, &["status", "--porcelain"]);
        assert!(status.stdout.is_empty(), "{status:?}");
        assert!(git(root, &["add", "-f", name]).status.success());
        if rename {
            assert!(git(root, &["rm", "ordinary.txt"]).status.success());
        }
        assert!(
            git(root, &["commit", "-m", "note\n\nChangelog: skip (fixture)"])
                .status
                .success()
        );
        let result = test_python::command()
            .arg(source.join("tools/check_changelog_docs.py"))
            .args(["--base", "base", "--cwd", root.to_str().unwrap()])
            .output()
            .unwrap();
        assert!(!result.status.success(), "{result:?}");
        let stdout = String::from_utf8_lossy(&result.stdout);
        assert!(
            stdout.contains(&format!("writer status file must not be committed: {name}")),
            "{stdout}"
        );
        assert!(git(root, &["rm", name]).status.success());
        assert!(git(
            root,
            &["commit", "-m", "remove\n\nChangelog: skip (fixture)"]
        )
        .status
        .success());
        let result = test_python::command()
            .arg(source.join("tools/check_changelog_docs.py"))
            .args(["--base", "HEAD~1", "--cwd", root.to_str().unwrap()])
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
        let full_range = test_python::command()
            .arg(source.join("tools/check_changelog_docs.py"))
            .args(["--base", "base", "--cwd", root.to_str().unwrap()])
            .output()
            .unwrap();
        assert!(!full_range.status.success());
        assert!(String::from_utf8_lossy(&full_range.stdout)
            .contains(&format!("writer status file must not be committed: {name}")));
    }
}

/// Dispatch uses the default main base, so the first lane commit can carry the fragment.
#[test]
fn dispatch_changelog_checks_the_whole_lane() {
    let job = workflow_job("changelog-docs");
    assert!(!job.contains("HEAD~1"), "{job}");
    assert!(job.contains(concat!(
        "        if: ${{ github.event_name == 'workflow_dispatch' }}\n",
        "        run: git fetch origin main:refs/remotes/origin/main"
    )));
    assert!(job.lines().any(|line| line
        == concat!(
            "          CHANGELOG_BASE: ${{ github.event_name == 'push' && ",
            "github.event.before != '0000000000000000000000000000000000000000' && ",
            "github.event.before || github.event.merge_group.base_sha || '' }}"
        )));

    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for has_fragment in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let run = |args: &[&str]| {
            let output = git(root, args);
            assert!(output.status.success(), "{args:?}: {output:?}");
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        run(&["init", "-b", "main", "--template="]);
        run(&["commit", "--allow-empty", "-m", "base"]);
        let base = run(&["rev-parse", "HEAD"]);
        run(&["switch", "-c", "lane"]);
        if has_fragment {
            std::fs::create_dir(root.join("changelog.d")).unwrap();
            std::fs::write(root.join("changelog.d/lane.md"), "- Lane change\n").unwrap();
            run(&["add", "changelog.d/lane.md"]);
        }
        run(&["commit", "--allow-empty", "-m", "start lane"]);
        std::fs::write(root.join("code.rs"), "fn example() {}\n").unwrap();
        run(&["add", "code.rs"]);
        run(&["commit", "-m", "finish lane"]);
        run(&["switch", "main"]);
        run(&["commit", "--allow-empty", "-m", "main advances"]);
        run(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
        run(&["switch", "lane"]);
        assert_eq!(run(&["merge-base", "HEAD", "origin/main"]), base);
        let result = test_python::command()
            .arg(source.join("tools/check_changelog_docs.py"))
            .current_dir(root)
            .env_remove("CHANGELOG_BASE")
            .output()
            .unwrap();
        assert_eq!(result.status.success(), has_fragment, "{result:?}");
        if !has_fragment {
            assert!(String::from_utf8_lossy(&result.stdout).contains("changelog.d"));
        }
    }
}

/// Read one top-level job from the checked-in workflow's indented job list.
fn workflow_job(name: &str) -> &'static str {
    let workflow = include_str!("../../../.github/workflows/tests.yml");
    let start = workflow.split_once(&format!("\n  {name}:\n")).unwrap().1;
    let next = start
        .match_indices("\n  ")
        .find(|(index, _)| {
            let line = start[index + 3..].lines().next().unwrap_or_default();
            !line.starts_with([' ', '#']) && line.ends_with(':')
        })
        .map_or(start.len(), |(index, _)| index);
    &start[..next]
}

/// Keep the always-on jobs gated by select and preserve the file-size ratchet.
#[test]
fn test_workflow_gate_needs_every_always_job() {
    let selector = include_str!("../../../tools/ci_select.py");
    let constants = selector
        .split_once("ALWAYS: tuple[str, ...] = (")
        .unwrap()
        .1;
    let always = constants.split_once(')').unwrap().0;
    let gate = workflow_job("ci-gate");
    let dependencies = gate
        .lines()
        .find_map(|line| line.strip_prefix("    needs: ["))
        .unwrap()
        .strip_suffix(']')
        .unwrap();
    for name in always.split(", ").map(|name| name.trim_matches('"')) {
        assert!(dependencies.split(", ").any(|item| item == name), "{name}");
        let job = workflow_job(name);
        assert!(
            job.lines().any(|line| line == "    needs: select"),
            "{name}"
        );
        assert!(
            job.lines().any(|line| line
                == concat!(
                    "    if: ${{ !cancelled() && needs.select.outputs.duplicate == '' ",
                    "&& needs.select.result != 'skipped' }}"
                )),
            "{name}"
        );
    }
    // Pin select's admission for draft lane and metadata-only edits. Both jobs
    // inherit that admission through the dependency asserted above.
    assert!(workflow_job("select").lines().any(|line| line
        == concat!(
            "    if: &run-suites ${{ !(github.event_name == 'pull_request' && ",
            "github.event.pull_request.draft && startsWith(github.head_ref, 'lane/') && ",
            "!github.event.changes.base) && !(github.event_name == 'pull_request' && ",
            "github.event.action == 'edited' && !github.event.changes.base && ",
            "(github.event.changes.body || github.event.changes.title)) }}"
        )));
    let size = workflow_job("file-size");
    assert!(size.lines().any(|line| line
        == concat!(
        "          FILESIZE_REQUIRE_BASE: ${{ github.event_name == 'push' && ",
        "github.event.before != '0000000000000000000000000000000000000000' && ",
        "github.event.before || github.event_name == 'pull_request' && 'origin/main' || 'HEAD~1' }}"
    )));
    for job in [size, workflow_job("changelog-docs")] {
        assert!(job.contains("      - uses: actions/checkout@v4\n        with: {fetch-depth: 0}"));
    }
}
