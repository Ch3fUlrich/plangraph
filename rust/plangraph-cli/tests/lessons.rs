use serde_json::json;
use std::fs;
use std::net::TcpListener;
use std::path::PathBuf;

#[path = "lessons/keeper_fixture.rs"]
mod keeper_fixture;
use keeper_fixture::{command, item, keeper, lessons, seen, stdout};

const FIXTURE: &str = include_str!("fixtures/lessons/catalogue.jsonl");

fn catalogue() -> (tempfile::TempDir, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("catalogue.jsonl");
    fs::write(&path, FIXTURE).unwrap();
    (root, path)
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
    let (output, requests) = seen(
        &path,
        "plangraph:LE-SHARED-TARGET-LOCK",
        "open",
        0,
        "writers blocked again",
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), FIXTURE);
    assert!(output.status.success(), "{output:?}");
    assert!(stdout(&output).contains("plangraph:LE-SHARED-TARGET-LOCK recurrences 1"));
    let calls: Vec<_> = requests.try_iter().collect();
    assert_eq!(calls.len(), 2);
    assert!(calls[0].0.starts_with("GET /v1/show?"));
    assert!(calls[1].0.starts_with("POST /v1/incident"));
    assert_eq!(
        calls[1].1,
        json!({"key":"plangraph:LE-SHARED-TARGET-LOCK","text":"writers blocked again"})
    );
}

#[test]
fn seen_accepts_the_id_without_its_project() {
    let (_root, path) = catalogue();
    let (output, _requests) = seen(&path, "LE-SHARED-TARGET-LOCK", "open", 0, "again");
    assert!(output.status.success(), "{output:?}");
    assert!(stdout(&output).contains("plangraph:LE-SHARED-TARGET-LOCK recurrences 1"));
}

#[test]
fn second_recurrence_of_a_cancelled_lesson_prints_a_define_command_for_a_successor() {
    let (_root, path) = catalogue();
    let (output, requests) = seen(
        &path,
        "plangraph:LE-STALE-HOOK",
        "cancelled",
        1,
        "hook judged with old tools on 12-06",
    );
    assert_eq!(requests.try_iter().count(), 1);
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
    let (output, requests) = seen(
        &path,
        "plangraph:LE-DISK-FULL",
        "open",
        1,
        "disk full on 12-06",
    );
    assert!(output.status.success(), "{output:?}");
    assert!(stdout(&output).contains("plangraph:LE-DISK-FULL recurrences 2"));
    let calls: Vec<_> = requests.try_iter().collect();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[1].1["text"], "disk full on 12-06");
}

#[test]
fn second_recurrence_of_a_lesson_in_review_prints_the_reopen_verb() {
    let (_root, path) = catalogue();
    let (output, _requests) = seen(
        &path,
        "plangraph:LE-SEAT-QUOTA",
        "in_review",
        1,
        "it's back",
    );
    let text = stdout(&output);
    assert!(
        text.contains("reopen: pg reopen plangraph:LE-SEAT-QUOTA D-NNN --reason 'recurrence 2: it'\\''s back'"),
        "{text}"
    );
}

#[test]
fn seen_refuses_an_unknown_key_and_leaves_the_file_alone() {
    let (_root, path) = catalogue();
    let (mut cmd, requests) = keeper(&path, vec![("404 Not Found", json!({"error":"not_found"}))]);
    let output = cmd
        .args(["seen", "plangraph:LE-NOPE", "--note", "x", "--catalogue"])
        .arg(&path)
        .output()
        .unwrap();
    assert_eq!(requests.try_iter().count(), 1);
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
    let search = command()
        .args(["search", "cargo"])
        .current_dir(&nested)
        .output()
        .unwrap();
    assert!(search.status.success(), "{search:?}");
    assert!(stdout(&search).contains("plangraph:LE-SHARED-TARGET-LOCK"));
    let (mut cmd, _requests) = keeper(
        &path,
        vec![
            ("200 OK", item("plangraph:LE-DISK-FULL", "open", 1)),
            (
                "200 OK",
                json!({"key":"plangraph:LE-DISK-FULL","text":"nested"}),
            ),
        ],
    );
    let seen = cmd
        .args(["seen", "plangraph:LE-DISK-FULL", "--note", "nested"])
        .current_dir(&nested)
        .output()
        .unwrap();
    assert!(seen.status.success(), "{seen:?}");
    assert_eq!(fs::read_to_string(&path).unwrap(), FIXTURE);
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
    let (output, _requests) = seen(&path, "plangraph:LE-DISK-FULL", "open", 0, "mode");
    assert!(output.status.success(), "{output:?}");
    let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o644);
}

#[test]
fn seen_accepts_a_keeper_only_key() {
    let (_root, path) = catalogue();
    let key = "demo:LE-KEEPER-ONLY";
    let (output, requests) = seen(&path, key, "open", 0, "seen again");
    assert!(output.status.success(), "{output:?}");
    let calls: Vec<_> = requests.try_iter().collect();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[1].1, json!({"key":key,"text":"seen again"}));
    assert_eq!(fs::read_to_string(&path).unwrap(), FIXTURE);
}

#[test]
fn unreachable_keeper_leaves_catalogue_untouched() {
    let (_root, path) = catalogue();
    let token = path.with_extension("token");
    fs::write(&token, "fixture-token").unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    let output = command()
        .env("PG_URL", format!("http://{addr}"))
        .env("PG_TOKEN_FILE", token)
        .args([
            "seen",
            "plangraph:LE-DISK-FULL",
            "--note",
            "no keeper",
            "--catalogue",
        ])
        .arg(&path)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(fs::read_to_string(&path).unwrap(), FIXTURE);
}

#[test]
fn search_uses_keeper_incident_counts_with_archive_fallback() {
    let (_root, path) = catalogue();
    let (mut cmd, requests) = keeper(
        &path,
        vec![(
            "200 OK",
            json!({"items":[item("plangraph:LE-SHARED-TARGET-LOCK", "open", 7)]}),
        )],
    );
    let output = cmd
        .args(["search", "cargo", "--catalogue"])
        .arg(&path)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let text = stdout(&output);
    assert!(
        text.contains("plangraph:LE-SHARED-TARGET-LOCK (open, tooling, seen 7x)")
            || text
                .lines()
                .any(|line| line.contains("plangraph:LE-SHARED-TARGET-LOCK")
                    && line.contains("seen 7x")),
        "{text}"
    );
    let calls: Vec<_> = requests.try_iter().collect();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].0.starts_with("GET /v1/snapshot?"));
    assert_eq!(fs::read_to_string(&path).unwrap(), FIXTURE);
}
