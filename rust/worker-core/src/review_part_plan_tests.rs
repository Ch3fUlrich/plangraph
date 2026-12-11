use super::*;
use serde_json::json;

fn source(path: &str, patch: String) -> MeasuredPatch {
    MeasuredPatch {
        paths: vec![path.into()],
        bytes: patch.into_bytes(),
        item: None,
        generated: false,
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
