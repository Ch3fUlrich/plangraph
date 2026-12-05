use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const FIXTURE: &str = include_str!("fixtures/lessons/catalogue.jsonl");

fn catalogue() -> (tempfile::TempDir, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("catalogue.jsonl");
    fs::write(&path, FIXTURE).unwrap();
    (root, path)
}

fn lessons(catalogue: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_plangraph"))
        .arg("lessons")
        .args(args)
        .arg("--catalogue")
        .arg(catalogue)
        .output()
        .unwrap()
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn line_of<'a>(text: &'a str, key: &str) -> &'a str {
    text.lines()
        .find(|line| line.contains(&format!("\"key\":\"{key}\"")))
        .unwrap()
}

#[test]
fn search_ranks_entries_matching_more_terms_in_symptom_cause_and_title_first() {
    let (_root, path) = catalogue();
    let output = lessons(&path, &["search", "cargo", "lock"]);
    assert!(output.status.success(), "{output:?}");
    let text = stdout(&output);
    let first = text.find("plangraph:LE-SHARED-TARGET-LOCK").unwrap();
    let second = text.find("plangraph:LE-DISK-FULL").unwrap();
    assert!(first < second, "{text}");
    assert!(!text.contains("plangraph:LE-SEAT-QUOTA"), "{text}");
    assert!(text.contains("Parallel writers block on one shared cargo target lock"));
    assert!(text.contains(
        "cause: every writer used the same CARGO_TARGET_DIR, so one build lock serialised all of them"
    ));
    assert!(text.contains("fix: lease one pool slot per writer"));
    assert!(text.contains("enforced_by: rust/plangraph-cli/src/fast_check_target_tests.rs::wait_for_pool_slot_times_out_if_every_lease_stays_busy"));
    assert!(text.contains("enforced_by: none"), "{text}");
}

#[test]
fn search_names_the_item_a_merged_lesson_lives_in() {
    let (_root, path) = catalogue();
    let text = stdout(&lessons(&path, &["search", "gemini"]));
    assert!(
        text.contains("merged_into: plangraph:LE-ROUTE-EXHAUSTED"),
        "{text}"
    );
}

#[test]
fn search_without_a_match_exits_one() {
    let (_root, path) = catalogue();
    let output = lessons(&path, &["search", "kubernetes"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("no lesson matches"));
}

#[test]
fn search_honours_the_limit() {
    let (_root, path) = catalogue();
    let text = stdout(&lessons(&path, &["search", "the", "--limit", "1"]));
    assert_eq!(text.matches("enforced_by:").count(), 1, "{text}");
}

#[test]
fn seen_counts_a_recurrence_records_the_note_and_leaves_other_lines_unchanged() {
    let (_root, path) = catalogue();
    let output = lessons(
        &path,
        &[
            "seen",
            "plangraph:LE-SHARED-TARGET-LOCK",
            "--note",
            "writers blocked again",
        ],
    );
    assert!(output.status.success(), "{output:?}");
    let text = stdout(&output);
    assert!(
        text.contains("plangraph:LE-SHARED-TARGET-LOCK recurrences 1"),
        "{text}"
    );
    assert!(!text.contains("reopen:"), "{text}");
    let after = fs::read_to_string(&path).unwrap();
    let line = line_of(&after, "plangraph:LE-SHARED-TARGET-LOCK");
    assert!(line.contains("\"recurrences\":1"), "{line}");
    assert!(line.contains("writers blocked again"), "{line}");
    for key in [
        "plangraph:LE-DISK-FULL",
        "plangraph:LE-SEAT-QUOTA",
        "plangraph:LE-STALE-HOOK",
    ] {
        assert_eq!(line_of(&after, key), line_of(FIXTURE, key));
    }
    assert_eq!(after.lines().count(), FIXTURE.lines().count());
}

#[test]
fn seen_accepts_the_id_without_its_project() {
    let (_root, path) = catalogue();
    let output = lessons(&path, &["seen", "LE-SHARED-TARGET-LOCK", "--note", "again"]);
    assert!(output.status.success(), "{output:?}");
    assert!(stdout(&output).contains("plangraph:LE-SHARED-TARGET-LOCK recurrences 1"));
}

#[test]
fn second_recurrence_of_a_cancelled_lesson_prints_a_define_command_for_a_successor() {
    let (_root, path) = catalogue();
    let output = lessons(
        &path,
        &[
            "seen",
            "plangraph:LE-STALE-HOOK",
            "--note",
            "hook judged with old tools on 12-06",
        ],
    );
    assert!(output.status.success(), "{output:?}");
    let text = stdout(&output);
    assert!(
        text.contains("plangraph:LE-STALE-HOOK recurrences 2"),
        "{text}"
    );
    let command = text
        .lines()
        .find_map(|line| line.strip_prefix("reopen: "))
        .unwrap();
    assert!(
        command.ends_with(
            "> LE-STALE-HOOK-RECUR-2.json && pg define --file LE-STALE-HOOK-RECUR-2.json"
        ),
        "{command}"
    );
    assert!(
        command.contains("\"id\":\"LE-STALE-HOOK-RECUR-2\""),
        "{command}"
    );
    assert!(command.contains("\"project\":\"plangraph\""), "{command}");
    assert!(
        command.contains("hook judged with old tools on 12-06"),
        "{command}"
    );
    assert!(
        command.contains("read the tools from the pushed commit"),
        "{command}"
    );
}

#[test]
fn second_recurrence_of_an_open_lesson_prints_an_incident_command() {
    let (_root, path) = catalogue();
    let text = stdout(&lessons(
        &path,
        &[
            "seen",
            "plangraph:LE-DISK-FULL",
            "--note",
            "disk full on 12-06",
        ],
    ));
    assert!(
        text.contains(
            "reopen: pg incident plangraph:LE-DISK-FULL --text 'recurrence 2: disk full on 12-06'"
        ),
        "{text}"
    );
}

#[test]
fn second_recurrence_of_a_lesson_in_review_prints_the_reopen_verb() {
    let (_root, path) = catalogue();
    let text = stdout(&lessons(
        &path,
        &["seen", "plangraph:LE-SEAT-QUOTA", "--note", "it's back"],
    ));
    assert!(
        text.contains("reopen: pg reopen plangraph:LE-SEAT-QUOTA D-NNN --reason 'recurrence 2: it'\\''s back'"),
        "{text}"
    );
}

#[test]
fn seen_refuses_an_unknown_key_and_leaves_the_file_alone() {
    let (_root, path) = catalogue();
    let output = lessons(&path, &["seen", "plangraph:LE-NOPE", "--note", "x"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(fs::read_to_string(&path).unwrap(), FIXTURE);
}

#[test]
fn seen_needs_a_note() {
    let (_root, path) = catalogue();
    let output = lessons(&path, &["seen", "plangraph:LE-DISK-FULL"]);
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert_eq!(fs::read_to_string(&path).unwrap(), FIXTURE);
}

#[test]
fn a_line_missing_a_required_field_is_refused_with_its_line_number() {
    let (_root, path) = catalogue();
    fs::write(&path, format!("{FIXTURE}{{\"key\":\"plangraph:LE-X\"}}\n")).unwrap();
    let output = lessons(&path, &["search", "cargo"]);
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("line 5"), "{stderr}");
    assert!(stderr.contains("title"), "{stderr}");
}

#[test]
fn search_and_seen_find_the_catalogue_above_a_nested_working_directory() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir_all(root.path().join("lessons")).unwrap();
    let path = root.path().join("lessons/catalogue.jsonl");
    fs::write(&path, FIXTURE).unwrap();
    let nested = root.path().join("rust/plangraph-cli/src");
    fs::create_dir_all(&nested).unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_plangraph"))
            .arg("lessons")
            .args(args)
            .current_dir(&nested)
            .output()
            .unwrap()
    };
    let search = run(&["search", "cargo"]);
    assert!(search.status.success(), "{search:?}");
    assert!(stdout(&search).contains("plangraph:LE-SHARED-TARGET-LOCK"));
    let seen = run(&["seen", "plangraph:LE-DISK-FULL", "--note", "nested"]);
    assert!(seen.status.success(), "{seen:?}");
    let after = fs::read_to_string(&path).unwrap();
    assert!(line_of(&after, "plangraph:LE-DISK-FULL").contains("\"recurrences\":2"));
}

#[test]
fn a_term_found_only_in_a_fix_is_listed_below_a_title_and_cause_match() {
    let (_root, path) = catalogue();
    let text = stdout(&lessons(&path, &["search", "pool"]));
    let title_hit = text.find("plangraph:LE-SEAT-QUOTA").unwrap();
    let fix_hit = text.find("plangraph:LE-SHARED-TARGET-LOCK").unwrap();
    assert!(title_hit < fix_hit, "{text}");
    let only_fix = stdout(&lessons(&path, &["search", "slot"]));
    assert!(
        only_fix.contains("plangraph:LE-SHARED-TARGET-LOCK"),
        "{only_fix}"
    );
}

#[cfg(unix)]
#[test]
fn seen_keeps_the_catalogue_file_mode() {
    use std::os::unix::fs::PermissionsExt;
    let (_root, path) = catalogue();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    let output = lessons(&path, &["seen", "plangraph:LE-DISK-FULL", "--note", "mode"]);
    assert!(output.status.success(), "{output:?}");
    let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o644);
}
