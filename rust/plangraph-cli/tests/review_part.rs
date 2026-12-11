//! `plangraph review --item A --item B`: every route and spawn card of a landed part names all
//! of its items and the head the freshness check resolved, so merge close finds one seat for
//! each landed key.
#![cfg(unix)]

mod review_support;
use review_support::*;
use serde_json::{json, Value};
use std::{fs, path::Path, process::Command};

fn three_file_part(work: &Path) -> String {
    git(work, &["checkout", "-b", "feat"]);
    for (dir, name, fill) in [
        ("alpha", "a.rs", "a"),
        ("beta", "b.rs", "b"),
        ("gamma", "c.rs", "c"),
    ] {
        fs::create_dir_all(work.join(dir)).unwrap();
        fs::write(
            work.join(dir).join(name),
            format!("// {}\n", fill.repeat(260)),
        )
        .unwrap();
    }
    git(work, &["add", "."]);
    git(work, &["commit", "-m", "part\n\nWriter: gemini run-1"]);
    git(work, &["rev-parse", "HEAD"])
}

fn review(
    tmp: &Path,
    work: &Path,
    base: &str,
    mode: &str,
    items: &[String],
    run: usize,
) -> (std::process::Output, Vec<Value>) {
    let state = tmp.join(format!("state-{run}"));
    let log = tmp.join(format!("spawner-{run}.jsonl"));
    let approval = tmp.join(format!("approval-{run}.txt"));
    let mock = write_mock_spawner(tmp, &state, &log, mode);
    let mut cmd = Command::new(plangraph_bin());
    // The head is a branch name: the card must carry the SHA it resolves to.
    cmd.args([
        "review",
        "--repo",
        work.to_str().unwrap(),
        "--base",
        base,
        "--head",
        "feat",
    ]);
    for key in items {
        cmd.args(["--item", key]);
    }
    let out = cmd
        .args(["--state", state.to_str().unwrap(), "--no-fetch"])
        .args(["--approval", approval.to_str().unwrap()])
        .env("PLANGRAPH_SPAWNER_CMD", &mock)
        .env("PYTHONPATH", repo_root().join("src"))
        .output()
        .unwrap();
    let rows = fs::read_to_string(&log)
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    (out, rows)
}

fn keys(list: &[&str]) -> Vec<String> {
    list.iter().map(|k| k.to_string()).collect()
}

#[test]
fn review_part_passes_every_key_and_the_resolved_head() {
    let (tmp, work, _bare, base) = init_repo_with_origin();
    let head = three_file_part(&work);
    let mut run = 0;

    for mode in ["fenced_pass", "split_pass"] {
        run += 1;
        let items = keys(&["demo:A", "demo:B", "demo:A"]);
        let (out, rows) = review(tmp.path(), &work, &base, mode, &items, run);
        assert_eq!(out.status.code(), Some(0), "{mode}: {out:?}");
        let spawns = rows.iter().filter(|row| row["verb"] == "spawn").count();
        assert!(
            rows.iter().any(|row| row["verb"] == "route"),
            "{mode}: {rows:?}"
        );
        assert!(
            spawns >= if mode == "split_pass" { 2 } else { 1 },
            "{mode}: {rows:?}"
        );
        for row in &rows {
            assert_eq!(row["item"], "demo:A", "{mode}: {row}");
            assert_eq!(
                row["item_keys"],
                json!(["demo:A", "demo:B"]),
                "{mode}: {row}"
            );
            assert_eq!(row["diff_ref"]["head"], head, "{mode}: {row}");
        }
    }

    // One key and no key keep the legacy card: no roster field.
    for items in [keys(&["demo:A"]), keys(&[])] {
        run += 1;
        let (out, rows) = review(tmp.path(), &work, &base, "fenced_pass", &items, run);
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        assert!(!rows.is_empty());
        for row in &rows {
            let primary = items.first().map_or(Value::Null, |k| json!(k));
            assert_eq!(row["item"], primary, "{row}");
            assert_eq!(row["item_keys"], Value::Null, "{row}");
            assert_eq!(row["diff_ref"]["head"], head, "{row}");
        }
    }

    // A malformed or oversized list is refused before any route or spawn.
    let oversized: Vec<String> = (0..51).map(|i| format!("demo:K{i}")).collect();
    for (items, reason) in [
        (keys(&["demo:A", "not a key"]), "invalid --item key"),
        (oversized, "exceed the maximum of 50"),
    ] {
        run += 1;
        let (out, rows) = review(tmp.path(), &work, &base, "fenced_pass", &items, run);
        assert_eq!(out.status.code(), Some(2), "{out:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains(reason),
            "{out:?}"
        );
        assert!(rows.is_empty(), "{rows:?}");
    }
}
