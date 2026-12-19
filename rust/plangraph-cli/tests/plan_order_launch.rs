#![cfg(unix)]

use serde_json::{json, Value};
use std::fs;
use std::process::Command;

const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";

/// Capture the real CLI request at the spawner boundary.
fn launch(kind: &str, card: Value, options: &[&str]) -> (String, Value) {
    let dir = tempfile::tempdir().unwrap();
    let card_path = dir.path().join("card.json");
    let prompt = dir.path().join("brief.md");
    let mock = dir.path().join("spawner");
    fs::write(&card_path, card.to_string()).unwrap();
    fs::write(&prompt, "Read the batch brief.").unwrap();
    fs::write(
        &mock,
        r#"for arg do
    case "$arg" in @*) cp "${arg#@}" "$CAPTURE.card" ;; esac
done
pwd -P > "$CAPTURE.cwd"
printf '%s\n' "$@" > "$CAPTURE"
"#,
    )
    .unwrap();
    let capture = dir.path().join("args");
    let out = Command::new(env!("CARGO_BIN_EXE_plangraph"))
        .args(["launch", kind, "--card"])
        .arg(&card_path)
        .arg("--prompt-file")
        .arg(prompt)
        .args(options)
        .env("PLANGRAPH_SPAWNER_CMD", format!("sh {}", mock.display()))
        .env("CAPTURE", &capture)
        .env(
            "PYTHONPATH",
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../src")
                .canonicalize()
                .unwrap(),
        )
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let expected_cwd = card["diff_ref"]["repo"]
        .as_str()
        .or_else(|| card["repo"].as_str())
        .unwrap();
    assert_eq!(
        fs::read_to_string(capture.with_extension("cwd"))
            .unwrap()
            .trim(),
        std::path::Path::new(expected_cwd)
            .canonicalize()
            .unwrap()
            .to_string_lossy()
    );
    let args = fs::read_to_string(&capture).unwrap();
    let sent = fs::read(capture.with_extension("card")).unwrap();
    (args, serde_json::from_slice(&sent).unwrap())
}

#[test]
fn agy_writer_uses_spawner_placement_without_a_host_or_leg_pin() {
    let repo = tempfile::tempdir().unwrap();
    let (args, sent) = launch(
        "writer",
        json!({"repo":repo.path(), "head":HEAD, "item_keys":["demo:ONE","demo:TWO"]}),
        &[],
    );
    assert!(args.contains("\n--role\nimplement\n"));
    assert!(args.contains("\n--cwd\n"));
    assert!(!args.contains("--host") && !args.contains("--leg"));
    assert_eq!(sent["item_keys"], json!(["demo:ONE", "demo:TWO"]));
    assert_eq!(sent["head"], HEAD);
}

#[test]
fn a_seat_start_passes_both_part_keys_and_the_exact_head_to_the_spawner() {
    let repo = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let output = pg_worker_core::git_test_support::command(repo.path())
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "-q"]);
    git(&["commit", "--allow-empty", "-qm", "base"]);
    let base = git(&["rev-parse", "HEAD"]);
    git(&["commit", "--allow-empty", "-qm", "first\n\nWriter: gpt-5"]);
    git(&[
        "commit",
        "--allow-empty",
        "-qm",
        "second\n\nWriter: claude-opus-4.6",
    ]);
    let head = git(&["rev-parse", "HEAD"]);
    let (args, sent) = launch(
        "seat",
        json!({"item":"demo:ONE","item_keys":["demo:ONE","demo:TWO"],
            "diff_ref":{"repo":repo.path(),"base":base,"head":head}}),
        &["--parent-session", "controller-0001"],
    );
    assert!(args.contains("\n--exclude-family\nanthropic\n"), "{args}");
    assert!(args.contains("\n--exclude-family\nopenai\n"), "{args}");
    assert_eq!(sent["parent_session"], "controller-0001");
    assert!(args.contains("\n--role\nreview\n"));
    assert!(args.contains("\n--seats\n"));
    assert!(!args.contains("--cwd") && !args.contains("--host") && !args.contains("--leg"));
    assert_eq!(sent["item_keys"], json!(["demo:ONE", "demo:TWO"]));
    assert_eq!(sent["diff_ref"]["head"], head);
    assert_eq!(sent["diff_ref"]["repo"], json!(repo.path()));
    assert_eq!(sent["diff_ref"]["base"], base);
    assert_eq!(sent["review_workspace"], true);
    assert_eq!(sent["repository_review_required"], true);
}

#[test]
fn native_writer_accepts_a_base_ref_without_a_head_and_forwards_its_parent() {
    let repo = tempfile::tempdir().unwrap();
    let (args, sent) = launch(
        "writer",
        json!({"run_kind":"native-codex","repo":repo.path(),"base_ref":"refs/heads/main",
            "item_keys":["demo:ONE"]}),
        &["--parent-session", "controller-0001"],
    );
    assert!(args.contains("\n--role\nimplement\n"));
    assert!(args.contains("\n--parent-session\ncontroller-0001\n"));
    assert!(!args.contains("--cwd") && !args.contains("--host") && !args.contains("--leg"));
    assert_eq!(sent["base_ref"], "refs/heads/main");
    assert_eq!(sent["parent_session"], "controller-0001");
    assert!(sent.get("head").is_none());
}
