use super::*;
use serde_json::json;

fn source(path: &str, patch: String) -> MeasuredPatch {
    MeasuredPatch {
        paths: vec![path.into()],
        bytes: patch.into_bytes(),
        item: None,
        generated: false,
        omitted: false,
    }
}

fn plan(files: &[MeasuredPatch], policy: Value) -> ReviewPlan {
    let leg = json!({"id": "fixture", "tool_mode": "tools"});
    plan_review_parts(
        "base",
        "head",
        files,
        ReviewLimits::from_policy(&policy, &leg),
        &leg,
        "",
        false,
        false,
    )
    .unwrap()
}

/// The whole-file grouping planner refuses raw binary evidence for inline seats.
#[test]
fn review_regression_groups_refuse_raw_binary_for_inline_seats() {
    let (repo, git) = git_fixture();
    git(&["commit", "--allow-empty", "-qm", "base"]);
    std::fs::write(repo.path().join("blob.bin"), b"\0binary").unwrap();
    git(&["add", "blob.bin"]);
    git(&["commit", "-qm", "binary"]);
    let patch = git(&["diff", "--binary", "HEAD^", "HEAD", "--", "blob.bin"]);
    let files = vec![("blob.bin".into(), patch.into_bytes())];
    let tools = json!({"tool_mode":"tools"});
    assert_eq!(
        plan_groups_from_measured(files.clone(), &tools, "", false).unwrap(),
        vec![vec!["blob.bin"]]
    );
    let inline = json!({"tool_mode":"inline-only"});
    let error = plan_groups_from_measured(files, &inline, "", true).unwrap_err();
    assert!(error.contains("binary patch"), "{error}");
}

/// Create a repository for pinned patch measurements.
fn git_fixture() -> (tempfile::TempDir, impl Fn(&[&str]) -> String) {
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path().to_owned();
    let git = move |args: &[&str]| {
        let output = crate::git_test_support::command(&root)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "-q"]);
    (repo, git)
}

#[test]
fn review_parts_exactly_cover_an_over_cap_hunk() {
    let lines: Vec<_> = (1..=1500).map(|n| format!("+line {n}")).collect();
    let files = [source(
        "src/lib.rs",
        format!("@@ -0,0 +1,1500 @@\n{}\n", lines.join("\n")),
    )];
    let default = plan(&files, Value::Null);
    assert_eq!(
        default.manifest.digest(),
        plan(&files, Value::Null).manifest.digest()
    );
    let counts: Vec<_> = default
        .manifest
        .parts
        .iter()
        .map(|part| part.changed_lines)
        .collect();
    assert_eq!(counts, [400, 400, 400, 300]);
    let delivered: Vec<_> = default
        .patches
        .iter()
        .flat_map(|patch| {
            std::str::from_utf8(patch)
                .unwrap()
                .lines()
                .filter(|line| line.starts_with('+'))
        })
        .collect();
    assert_eq!(delivered, lines);
    let smaller = plan(
        &files,
        json!({"legs": {"fixture": {"max_changed_lines": 100}}}),
    );
    assert_eq!(smaller.manifest.parts.len(), 15);
    assert_ne!(default.manifest.digest(), smaller.manifest.digest());
}

#[test]
fn review_parts_keep_file_metadata_and_both_rename_paths() {
    let repo = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let output = crate::git_test_support::command(repo.path())
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "-q"]);
    std::fs::write(repo.path().join("old.rs"), "body\n".repeat(100)).unwrap();
    git(&["add", "old.rs"]);
    git(&["commit", "-qm", "base"]);
    let base = git(&["rev-parse", "HEAD"]);
    git(&["mv", "old.rs", "new.rs"]);
    git(&["commit", "-qm", "rename", "-m", "Plan-Item: demo:FIX"]);
    let head = git(&["rev-parse", "HEAD"]);
    let files =
        measure_review_patches(repo.path(), &base, &head, Some(&["new.rs".into()])).unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].item.as_deref(), Some("demo:FIX"));
    let manifest = plan(&files, Value::Null).manifest;
    assert_eq!(manifest.parts.len(), 1);
    assert_eq!(manifest.parts[0].paths, ["new.rs", "old.rs"]);
    assert_eq!(manifest.parts[0].file_count, 1);
}

#[test]
fn review_parts_keep_small_review_as_one_seat_and_auxiliary_files_together() {
    let files = [
        source(
            "src/lib.rs",
            format!("@@ -0,0 +1,100 @@\n{}", "+line\n".repeat(100)),
        ),
        source(
            "Cargo.lock",
            format!("@@ -0,0 +1,600 @@\n{}", "+line\n".repeat(600)),
        ),
        source(".docs-map", "@@ -0,0 +1 @@\n+map\n".into()),
    ];
    let manifest = plan(&files, Value::Null).manifest;
    assert_eq!(manifest.parts.len(), 1);
    assert_eq!(manifest.parts[0].changed_lines, 100);
    assert_eq!(manifest.parts[0].file_count, 1);
    assert_eq!(manifest.parts[0].paths.len(), 3);
}

/// Git evidence names omitted blobs and preserves a standalone assignment for each.
#[test]
fn split_executor_lists_binary_and_oversized_git_files_without_payloads() {
    let repo = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let output = crate::git_test_support::command(repo.path())
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "-q"]);
    git(&["commit", "--allow-empty", "-qm", "base"]);
    let base = git(&["rev-parse", "HEAD"]);
    std::fs::write(repo.path().join("blob.bin"), b"\0binary payload").unwrap();
    let large = format!("{}\n", "large payload".repeat(30_000));
    std::fs::write(repo.path().join("large.txt"), &large).unwrap();
    std::fs::write(repo.path().join("small.txt"), "review this line\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "files"]);
    let head = git(&["rev-parse", "HEAD"]);
    let files = super::measure_review_patches(repo.path(), &base, &head, None).unwrap();
    let limits = ReviewLimits::from_policy(&Value::Null, &Value::Null);
    let plan = plan_review_parts(
        &base,
        &head,
        &files,
        limits,
        &Value::Null,
        "review",
        false,
        false,
    )
    .unwrap();
    assert_eq!(plan.manifest.parts.len(), 3);
    for (name, size, forbidden) in [
        ("blob.bin", 15, "GIT binary patch"),
        ("large.txt", large.len(), "large payload"),
    ] {
        let index = plan
            .manifest
            .parts
            .iter()
            .position(|part| part.paths == [name])
            .unwrap();
        assert!(
            plan.manifest.parts[index].hunks.is_empty(),
            "a file summary has no hunks and must not reuse a prior patch verdict"
        );
        let evidence = String::from_utf8_lossy(&plan.patches[index]);
        assert!(
            evidence.contains(name) && evidence.contains(&format!("{size} bytes")),
            "{evidence}"
        );
        assert!(!evidence.contains(forbidden), "{evidence}");
    }
    assert!(plan
        .patches
        .iter()
        .any(|patch| String::from_utf8_lossy(patch).contains("+review this line")));
}

/// Keep small edits in large blobs and split a large text edit into reviewable hunks.
#[test]
fn review_parts_measure_text_patches_by_changes_instead_of_blob_size() {
    let (repo, git) = git_fixture();
    let original = "unchanged filler\n".repeat(30_000);
    std::fs::write(repo.path().join("existing.txt"), &original).unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "base"]);
    let base = git(&["rev-parse", "HEAD"]);
    std::fs::write(
        repo.path().join("existing.txt"),
        format!("{original}small edit\n"),
    )
    .unwrap();
    let added = "reviewable added line\n".repeat(14_000);
    std::fs::write(repo.path().join("added.txt"), &added).unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "text changes"]);
    let head = git(&["rev-parse", "HEAD"]);
    let files = measure_review_patches(repo.path(), &base, &head, None).unwrap();
    assert!(files.iter().all(|file| !file.omitted));
    assert!(files[0].bytes.len() > DEFAULT_DIFF_CAP);
    let plan = plan(&files, Value::Null);
    assert_eq!(
        plan.manifest
            .parts
            .iter()
            .map(|part| part.changed_lines)
            .sum::<usize>(),
        14_001
    );
    assert!(plan
        .patches
        .iter()
        .any(|patch| String::from_utf8_lossy(patch).contains("+small edit")));
}

/// A binary rename needs the old and new blob sizes, without consulting unrelated objects.
#[test]
fn review_parts_summarize_binary_rename_once() {
    let (repo, git) = git_fixture();
    std::fs::write(repo.path().join("old.bin"), [0; 512]).unwrap();
    git(&["add", "old.bin"]);
    git(&["commit", "-qm", "base"]);
    let base = git(&["rev-parse", "HEAD"]);
    git(&["mv", "old.bin", "new.bin"]);
    let mut changed = vec![0; 512];
    changed.extend([1; 64]);
    std::fs::write(repo.path().join("new.bin"), changed).unwrap();
    git(&["add", "new.bin"]);
    git(&["commit", "-qm", "rename"]);
    let head = git(&["rev-parse", "HEAD"]);
    let files =
        measure_review_patches(repo.path(), &base, &head, Some(&["new.bin".into()])).unwrap();
    assert_eq!(files.len(), 1);
    assert!(files[0].omitted);
    assert_eq!(
        String::from_utf8_lossy(&files[0].bytes),
        "old.bin (512 bytes) -> new.bin (576 bytes): diff omitted (binary).\n"
    );
}

/// Use the old blob from the same merge base that supplies the patch's old side.
#[test]
fn review_parts_summarize_binary_from_the_merge_base_on_diverged_branches() {
    let (repo, git) = git_fixture();
    let blob = repo.path().join("blob.bin");
    std::fs::write(&blob, [0; 8]).unwrap();
    git(&["add", "blob.bin"]);
    git(&["commit", "-qm", "common ancestor"]);
    let common = git(&["rev-parse", "HEAD"]);
    std::fs::write(&blob, [0; 16]).unwrap();
    git(&["commit", "-qam", "base-only change"]);
    let base = git(&["rev-parse", "HEAD"]);
    git(&["checkout", "--detach", &common]);
    std::fs::write(&blob, [0; 32]).unwrap();
    git(&["commit", "-qam", "head-only change"]);
    let head = git(&["rev-parse", "HEAD"]);

    let files = measure_review_patches(repo.path(), &base, &head, None).unwrap();
    assert_eq!(files.len(), 1);
    assert!(files[0].omitted);
    assert_eq!(
        files[0].bytes,
        b"blob.bin (32 bytes, formerly 8 bytes): diff omitted (binary).\n"
    );
}

/// A stable unrelated tree entry must not be resolved to measure one changed file.
#[test]
fn review_parts_ignore_unrelated_blob_sizes() {
    let (repo, git) = git_fixture();
    std::fs::write(repo.path().join("unrelated.bin"), b"unrelated").unwrap();
    git(&["add", "unrelated.bin"]);
    git(&["commit", "-qm", "base"]);
    let base = git(&["rev-parse", "HEAD"]);
    std::fs::create_dir(repo.path().join("sub")).unwrap();
    std::fs::write(repo.path().join("sub/blob.bin"), b"\0payload").unwrap();
    git(&["add", "sub/blob.bin"]);
    git(&["commit", "-qm", "binary change"]);
    let head = git(&["rev-parse", "HEAD"]);
    let oid = git(&["rev-parse", "HEAD:unrelated.bin"]);
    let (prefix, suffix) = oid.split_at(2);
    std::fs::remove_file(repo.path().join(".git/objects").join(prefix).join(suffix)).unwrap();
    let files = measure_review_patches(repo.path(), &base, &head, None).unwrap();
    assert_eq!(files.len(), 1);
    assert!(String::from_utf8_lossy(&files[0].bytes)
        .contains("sub/blob.bin (8 bytes, formerly absent)"));
}

/// Replacing a file with a directory must not duplicate the nested patch.
#[test]
fn review_parts_measure_each_git_entry_once() {
    let (repo, git) = git_fixture();
    std::fs::write(repo.path().join("entry"), "original\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "base"]);
    let base = git(&["rev-parse", "HEAD"]);
    std::fs::remove_file(repo.path().join("entry")).unwrap();
    std::fs::create_dir(repo.path().join("entry")).unwrap();
    std::fs::write(repo.path().join("entry/nested"), "replacement\n").unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-qm", "head"]);
    let head = git(&["rev-parse", "HEAD"]);
    let files = measure_review_patches(repo.path(), &base, &head, None).unwrap();
    assert_eq!(files.len(), 2);
    assert_eq!(files[0].paths, ["entry"]);
    assert_eq!(files[1].paths, ["entry/nested"]);
    let patch = git(&["diff", "--find-renames", &base, &head]);
    let combined: Vec<_> = files.into_iter().flat_map(|file| file.bytes).collect();
    assert_eq!(std::str::from_utf8(&combined).unwrap().trim_end(), patch);
    let scoped =
        measure_review_patches(repo.path(), &base, &head, Some(&["entry".into()])).unwrap();
    assert_eq!(scoped.len(), 1);
    assert!(!String::from_utf8_lossy(&scoped[0].bytes).contains("replacement"));
    #[cfg(unix)]
    {
        let nested = repo.path().join("entry/nested");
        std::fs::remove_file(&nested).unwrap();
        std::os::unix::fs::symlink("target", nested).unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-qm", "change file type"]);
        let linked = git(&["rev-parse", "HEAD"]);
        let files = measure_review_patches(repo.path(), &head, &linked, None).unwrap();
        assert_eq!(files.len(), 1);
        let patch = git(&["diff", "--find-renames", &head, &linked]);
        assert_eq!(
            std::str::from_utf8(&files[0].bytes).unwrap().trim_end(),
            patch
        );
    }
}

/// An integration seat must have files to cite even when the patch declares no symbols.
#[test]
fn integration_without_contracts_binds_changed_paths() {
    let repo = tempfile::tempdir().unwrap();
    let files = [
        source("first.txt", "@@ -0,0 +1 @@\n+first\n".into()),
        source("second.txt", "@@ -0,0 +1 @@\n+second\n".into()),
    ];
    let mut plan = plan(&files, json!({"max_files":1}));
    assert_eq!(plan.manifest.parts.len(), 2);
    add_integration_parts(
        &mut plan,
        repo.path(),
        &files,
        "Check the changes together",
        None,
    );
    let part = &plan.manifest.parts[2];
    assert_eq!(part.name.as_deref(), Some("integration"));
    assert_eq!(part.paths, ["first.txt", "second.txt"]);
}

/// Broad ranges assign each changed definition to a bounded tool discovery scope.
#[test]
fn large_integration_plan_covers_each_changed_contract() {
    let files: Vec<_> = (0..13)
        .map(|file| {
            let patch = (0..12)
                .map(|symbol| format!("+pub fn contract_{symbol}() {{}}\n"))
                .collect::<String>();
            source(
                &format!("src/file_{file}.rs"),
                format!("@@ -0,0 +1,12 @@\n{patch}"),
            )
        })
        .collect();
    let mut plan = plan(&files, Value::Null);
    let changed_parts = plan.manifest.parts.len();
    let repo = tempfile::tempdir().unwrap();
    add_integration_parts(&mut plan, repo.path(), &files, "Check readers", None);
    let integration = &plan.manifest.parts[changed_parts..];
    assert_eq!(integration.len(), 2);
    assert!(integration.iter().all(|part| part.paths.len() <= 12));
    for (index, part) in integration.iter().enumerate() {
        let evidence = std::str::from_utf8(&plan.patches[changed_parts + index]).unwrap();
        assert!(evidence.contains("unchanged readers"));
        for path in &part.paths {
            assert!(evidence.contains(path));
            for symbol in 0..12 {
                assert!(evidence.contains(&format!("contract_{symbol}")));
            }
        }
        assert!(part.dependency_digest.is_empty());
    }
}
