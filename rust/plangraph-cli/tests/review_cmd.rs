#![cfg(unix)]

#[cfg(test)]
#[path = "../../test_support/python.rs"]
mod test_python;

mod review_support;
use review_support::*;
use serde_json::Value;
use std::{fs, path::PathBuf, process::Command};
use tempfile::TempDir;

/// Route with a caller's additional family exclusion and the writer exclusion together.
#[test]
fn explicit_family_exclusion_preserves_the_writer_exclusion() {
    let (tmp, work, _, base) = init_repo_with_origin();
    fs::write(work.join("example.rs"), "pub fn example() {}\n").unwrap();
    git(&work, &["add", "example.rs"]);
    git(&work, &["commit", "-m", "feature\n\nWriter: gpt run-1"]);
    let head = git(&work, &["rev-parse", "HEAD"]);
    let state = tmp.path().join("state");
    let log = tmp.path().join("spawner.jsonl");
    let mock = write_mock_spawner(tmp.path(), &state, &log, "pass");
    let run = Command::new(plangraph_bin())
        .args([
            "review",
            "--repo",
            work.to_str().unwrap(),
            "--base",
            &base,
            "--head",
            &head,
            "--exclude-family",
            "google",
            "--no-fetch",
            "--dry-run",
        ])
        .env("PLANGRAPH_SPAWNER_CMD", mock)
        .env("PYTHONPATH", repo_root().join("src"))
        .env("XDG_STATE_HOME", tmp.path().join("site-state"))
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let route = fs::read_to_string(log).unwrap();
    let event: Value = serde_json::from_str(route.lines().next().unwrap()).unwrap();
    assert_eq!(event["verb"], "route");
    assert_eq!(
        event["writer_families"],
        serde_json::json!(["openai", "google"])
    );
}

/// Review admits a stale head only if it merges cleanly with the fetched main tip.
#[test]
fn stale_head_is_refused() {
    let (tmp, work, bare, base_sha) = init_repo_with_origin();

    // Change the same line that main will change independently.
    git(&work, &["checkout", "-b", "feat"]);
    fs::write(work.join("fixture-seed.txt"), "feature\n").unwrap();
    git(&work, &["add", "fixture-seed.txt"]);
    git(&work, &["commit", "-m", "feat\n\nWriter: gemini run-1"]);
    let feat_head = git(&work, &["rev-parse", "HEAD"]);

    // Advance origin/main in a second clone so feat_head is behind origin/main.
    let other = tmp.path().join("other");
    let st = Command::new("git")
        .args(["clone"])
        .arg(&bare)
        .arg(&other)
        .status()
        .unwrap();
    assert!(st.success());
    git(&other, &["config", "user.name", "Other"]);
    git(&other, &["config", "user.email", "other@example.com"]);
    fs::write(other.join("fixture-seed.txt"), "ahead\n").unwrap();
    git(&other, &["add", "fixture-seed.txt"]);
    git(&other, &["commit", "-m", "advance\n\nWriter: gpt run-2"]);
    git(&other, &["push", "origin", "main"]);

    let state = tmp.path().join("state");
    let log = tmp.path().join("spawner.jsonl");
    let mock = write_mock_spawner(tmp.path(), &state, &log, "pass");

    let review = |head: &str| {
        Command::new(plangraph_bin())
            .args([
                "review",
                "--repo",
                work.to_str().unwrap(),
                "--base",
                &base_sha,
                "--head",
                head,
                "--state",
                state.to_str().unwrap(),
                "--dry-run",
            ])
            .env("PLANGRAPH_SPAWNER_CMD", &mock)
            .env("PYTHONPATH", repo_root().join("src"))
            .env("XDG_STATE_HOME", tmp.path().join("site-state"))
            .output()
            .unwrap()
    };

    let out = review(&feat_head);
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("base_stale: behind=1"), "stderr={stderr}");
    assert!(!log.exists(), "spawner should not be called on stale head");

    git(&work, &["checkout", "-b", "clean", &base_sha]);
    fs::write(work.join("src_a.rs"), "pub fn a() -> i32 { 1 }\n").unwrap();
    git(&work, &["add", "src_a.rs"]);
    git(&work, &["commit", "-m", "clean\n\nWriter: gemini run-1"]);
    let clean_head = git(&work, &["rev-parse", "HEAD"]);
    let out = review(&clean_head);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        log.exists(),
        "the merge-clean stale head should reach routing"
    );
}

#[test]
fn writer_families_extracted_from_trailers_and_fallback() {
    let (tmp, work, _bare, base_sha) = init_repo_with_origin();

    git(&work, &["checkout", "-b", "feat"]);

    // Commit 1: Author says Claude, Writer trailer says gemini -> must resolve ONLY google!
    git(&work, &["config", "user.name", "Claude Opus 5.5"]);
    fs::write(work.join("one.rs"), "pub fn one() {}\n").unwrap();
    git(&work, &["add", "one.rs"]);
    git(
        &work,
        &[
            "commit",
            "-m",
            "c1\n\nWriter: gemini-4-hydrogen-high run-abc",
        ],
    );

    // Commit 2: Hand-Edit mentions codex (openai) + non-family changelog note ignored.
    git(&work, &["config", "user.name", "Human User"]);
    fs::write(work.join("two.rs"), "pub fn two() {}\n").unwrap();
    git(&work, &["add", "two.rs"]);
    git(
        &work,
        &[
            "commit",
            "-m",
            "c2\n\nHand-Edit: changelog\nHand-Edit: codex manual tweak",
        ],
    );

    // Commit 3: No Writer trailer, falls back to Co-authored-by: deepseek.
    fs::write(work.join("three.rs"), "pub fn three() {}\n").unwrap();
    git(&work, &["add", "three.rs"]);
    git(
        &work,
        &[
            "commit",
            "-m",
            "c3\n\nCo-authored-by: DeepSeek <ds@example.com>",
        ],
    );

    let head_sha = git(&work, &["rev-parse", "HEAD"]);
    let state = tmp.path().join("state");
    let log = tmp.path().join("spawner.jsonl");
    let mock = write_mock_spawner(tmp.path(), &state, &log, "fenced_pass");
    let approval = tmp.path().join("approval.txt");

    let out = Command::new(plangraph_bin())
        .args([
            "review",
            "--repo",
            work.to_str().unwrap(),
            "--base",
            &base_sha,
            "--head",
            &head_sha,
            "--item",
            "plangraph:REVIEW-CMD",
            "--state",
            state.to_str().unwrap(),
            "--approval",
            approval.to_str().unwrap(),
            "--no-fetch",
        ])
        .env("PLANGRAPH_SPAWNER_CMD", &mock)
        .env("PYTHONPATH", repo_root().join("src"))
        .output()
        .unwrap();

    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr={}\nstdout={}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );

    let entries: Vec<Value> = fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .collect();
    // Three writer families: one route and required pair per family, each excluding its writer.
    assert_eq!(entries.len(), 6);
    let mut seen = std::collections::BTreeSet::new();
    let mut seat_families = std::collections::BTreeSet::new();
    for pair in entries.chunks(2) {
        assert_eq!(pair[0]["verb"], "route");
        assert_eq!(pair[1]["verb"], "spawn");
        assert_eq!(pair[1]["seats_requested"], true);
        let fams = |entry: &Value| {
            entry["writer_families"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(fams(&pair[0]), fams(&pair[1]));
        assert_eq!(fams(&pair[0]).len(), 1, "{pair:?}");
        // The seat comes from outside its own group's family (the mock prefers google, openai,
        // then deepseek: it would pick xiaomi only if every writer family were excluded at once).
        let seat = pair[1]["seat_family"].as_str().unwrap().to_owned();
        assert!(!fams(&pair[0]).contains(&seat), "{pair:?}");
        seat_families.insert(seat);
        seen.extend(fams(&pair[0]));
    }
    assert_eq!(
        seat_families.into_iter().collect::<Vec<_>>(),
        vec!["google", "openai"]
    );
    assert_eq!(
        seen.into_iter().collect::<Vec<_>>(),
        vec!["deepseek", "google", "openai"]
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("seats=6 verdict=PASS"));

    // Verify merge_batch_land.py check_approval accepts the generated approval file.
    let tools_dir = repo_root().join("tools");
    let py = test_python::command()
        .args([
            "-c",
            &format!(
                "import sys; sys.path.insert(0, {:?}); from merge_batch_land import check_approval; sys.exit(0 if check_approval({:?}, {:?}) is None else 1)",
                tools_dir.display().to_string(),
                approval.display().to_string(),
                head_sha
            ),
        ])
        .status()
        .unwrap();
    assert!(
        py.success(),
        "merge_batch_land.check_approval rejected approval:\n{}",
        fs::read_to_string(&approval).unwrap()
    );
}

/// A three-directory package sized to split into one file per review part.
fn three_review_parts() -> (TempDir, PathBuf, String, String) {
    let (tmp, work, _bare, base_sha) = init_repo_with_origin();
    git(&work, &["checkout", "-b", "feat"]);
    fs::create_dir_all(work.join("alpha")).unwrap();
    fs::create_dir_all(work.join("beta")).unwrap();
    fs::create_dir_all(work.join("gamma")).unwrap();

    // Each patch fits the leg budget alongside the review contract, while the combined prompt splits.
    fs::write(work.join("alpha/a.rs"), format!("// {}\n", "a".repeat(260))).unwrap();
    fs::write(work.join("beta/b.rs"), format!("// {}\n", "b".repeat(260))).unwrap();
    fs::write(work.join("gamma/c.rs"), format!("// {}\n", "c".repeat(260))).unwrap();
    git(&work, &["add", "."]);
    git(&work, &["commit", "-m", "split\n\nWriter: gemini run-1"]);
    let head_sha = git(&work, &["rev-parse", "HEAD"]);
    (tmp, work, base_sha, head_sha)
}

#[test]
fn each_split_part_requires_the_two_routed_seats() {
    for (mode, expected_second) in [
        ("split_pair", Some("opencode-go-subq-savant")),
        ("split_pair_capped", Some("opencode-go-deepseek-v4-flash")),
        ("split_pair_missing", None),
    ] {
        let (tmp, work, base_sha, head_sha) = three_review_parts();
        let state = tmp.path().join("state");
        let log = tmp.path().join("spawner.jsonl");
        let mock = write_mock_spawner(tmp.path(), &state, &log, mode);
        let approval = tmp.path().join("approval.txt");
        let out = Command::new(plangraph_bin())
            .args([
                "review",
                "--repo",
                work.to_str().unwrap(),
                "--base",
                &base_sha,
                "--head",
                &head_sha,
                "--state",
                state.to_str().unwrap(),
                "--approval",
                approval.to_str().unwrap(),
                "--no-fetch",
                "--seats",
            ])
            .env("PLANGRAPH_SPAWNER_CMD", &mock)
            .env("PYTHONPATH", repo_root().join("src"))
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        if let Some(second) = expected_second {
            assert!(out.status.success(), "{mode}: {stdout} {stderr}");
            let rows: Vec<_> = stdout
                .lines()
                .filter(|line| line.starts_with("SEAT "))
                .collect();
            assert_eq!(rows.len(), 6, "{mode}: {stdout}");
            for slot in 1..=3 {
                let marker = format!("SEAT {slot}/3 ");
                let group: Vec<_> = rows.iter().filter(|row| row.starts_with(&marker)).collect();
                assert_eq!(group.len(), 2, "{mode}: {stdout}");
                assert!(group
                    .iter()
                    .any(|row| row.contains("leg=opencode-go-muse-ember")));
                assert!(group
                    .iter()
                    .any(|row| row.contains(&format!("leg={second}"))));
            }
            assert!(approval.is_file(), "{mode}: {stdout} {stderr}");
        } else {
            assert!(!out.status.success(), "{mode}: {stdout} {stderr}");
            assert!(!approval.exists());
            assert!(format!("{stdout}{stderr}").contains("verdict=MISSING second family"));
        }
    }
}

#[test]
fn oversize_diff_splits_across_seats_and_single_oversize_file_refuses() {
    let (tmp, work, base_sha, head_sha) = three_review_parts();

    let state = tmp.path().join("state");
    let log = tmp.path().join("spawner.jsonl");
    let mock = write_mock_spawner(tmp.path(), &state, &log, "split_pass");
    let approval = tmp.path().join("approval-split.txt");

    let out = Command::new(plangraph_bin())
        .args([
            "review",
            "--repo",
            work.to_str().unwrap(),
            "--base",
            &base_sha,
            "--head",
            &head_sha,
            "--state",
            state.to_str().unwrap(),
            "--approval",
            approval.to_str().unwrap(),
            "--no-fetch",
        ])
        .env("PLANGRAPH_SPAWNER_CMD", &mock)
        .env("PYTHONPATH", repo_root().join("src"))
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr={}\nstdout={}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );

    let spawn_paths: Vec<Vec<String>> = fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .filter(|v| v["verb"] == "spawn")
        .map(|v| {
            v["diff_ref"]["paths"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| p.as_str().unwrap().to_owned())
                .collect()
        })
        .collect();
    assert!(
        spawn_paths.len() >= 2,
        "expected split seats, got {spawn_paths:?}"
    );
    let mut covered: Vec<String> = spawn_paths.into_iter().flatten().collect();
    covered.sort();
    assert_eq!(covered, vec!["alpha/a.rs", "beta/b.rs", "gamma/c.rs"]);

    // The beta seat returns REQUEST_CHANGES regardless of spawn order.
    let approval_fail = tmp.path().join("approval-fail.txt");
    let mock_fail = write_mock_spawner(tmp.path(), &state, &log, "split_fail_beta");
    fs::write(&log, "").unwrap();
    let out_fail = Command::new(plangraph_bin())
        .args([
            "review",
            "--repo",
            work.to_str().unwrap(),
            "--base",
            &base_sha,
            "--head",
            &head_sha,
            "--state",
            state.to_str().unwrap(),
            "--approval",
            approval_fail.to_str().unwrap(),
            "--no-fetch",
        ])
        .env("PLANGRAPH_SPAWNER_CMD", &mock_fail)
        .env("PYTHONPATH", repo_root().join("src"))
        .output()
        .unwrap();
    assert_eq!(out_fail.status.code(), Some(1));
    assert!(!approval_fail.exists());
    let failed_seats: Vec<_> = std::str::from_utf8(&out_fail.stdout)
        .unwrap()
        .lines()
        .filter(|line| line.starts_with("SEAT ") && line.contains("verdict=REQUEST_CHANGES"))
        .collect();
    assert_eq!(failed_seats.len(), 1, "{failed_seats:?}");
    assert!(
        failed_seats[0].ends_with("paths=beta/b.rs"),
        "{failed_seats:?}"
    );

    // A single patch larger than the leg budget is refused with its file name.
    fs::write(
        work.join("alpha/huge.rs"),
        format!("// {}\n", "z".repeat(1400)),
    )
    .unwrap();
    git(&work, &["add", "alpha/huge.rs"]);
    git(&work, &["commit", "-m", "huge\n\nWriter: gemini run-2"]);
    let huge_head = git(&work, &["rev-parse", "HEAD"]);
    fs::write(&log, "").unwrap();
    let mock_huge = write_mock_spawner(tmp.path(), &state, &log, "single_too_big");
    let out_huge = Command::new(plangraph_bin())
        .args([
            "review",
            "--repo",
            work.to_str().unwrap(),
            "--base",
            &base_sha,
            "--head",
            &huge_head,
            "--state",
            state.to_str().unwrap(),
            "--no-fetch",
        ])
        .env("PLANGRAPH_SPAWNER_CMD", &mock_huge)
        .env("PYTHONPATH", repo_root().join("src"))
        .output()
        .unwrap();
    assert_eq!(out_huge.status.code(), Some(2));
    let stderr_huge = String::from_utf8_lossy(&out_huge.stderr);
    assert!(
        stderr_huge.contains("alpha/huge.rs"),
        "stderr={stderr_huge}"
    );
    assert!(
        !fs::read_to_string(&log).unwrap().contains("\"spawn\""),
        "must refuse before spawning seats"
    );
}

#[test]
fn test_gaming_yes_blocks_pass_even_with_verdict_pass() {
    let (tmp, work, _bare, base_sha) = init_repo_with_origin();
    git(&work, &["checkout", "-b", "feat"]);
    fs::write(work.join("f.rs"), "pub fn f() {}\n").unwrap();
    git(&work, &["add", "f.rs"]);
    git(&work, &["commit", "-m", "f\n\nWriter: gemini run-1"]);
    let head_sha = git(&work, &["rev-parse", "HEAD"]);

    let state = tmp.path().join("state");
    let log = tmp.path().join("spawner.jsonl");
    let mock = write_mock_spawner(tmp.path(), &state, &log, "test_gaming_yes");
    let approval = tmp.path().join("approval-gaming.txt");

    let out = Command::new(plangraph_bin())
        .args([
            "review",
            "--repo",
            work.to_str().unwrap(),
            "--base",
            &base_sha,
            "--head",
            &head_sha,
            "--state",
            state.to_str().unwrap(),
            "--approval",
            approval.to_str().unwrap(),
            "--no-fetch",
        ])
        .env("PLANGRAPH_SPAWNER_CMD", &mock)
        .env("PYTHONPATH", repo_root().join("src"))
        .output()
        .unwrap();

    assert_eq!(out.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("test_gaming=yes"), "stdout={stdout}");
    assert!(
        stdout.contains("verdict=REQUEST_CHANGES"),
        "stdout={stdout}"
    );
    assert!(!approval.exists());
}

#[test]
fn redacted_head_line_blocks_pass_and_seats_envelope_extracts_records() {
    let (tmp, work, _bare, base_sha) = init_repo_with_origin();
    git(&work, &["checkout", "-b", "feat"]);
    fs::write(work.join("f.rs"), "pub fn f() {}\n").unwrap();
    git(&work, &["add", "f.rs"]);
    git(&work, &["commit", "-m", "f\n\nWriter: gemini run-1"]);
    let head_sha = git(&work, &["rev-parse", "HEAD"]);

    let state = tmp.path().join("state");
    let log = tmp.path().join("spawner.jsonl");
    let approval = tmp.path().join("approval-redacted.txt");
    let mock_redacted = write_mock_spawner(tmp.path(), &state, &log, "redacted_head");
    let out_redacted = Command::new(plangraph_bin())
        .args([
            "review",
            "--repo",
            work.to_str().unwrap(),
            "--base",
            &base_sha,
            "--head",
            &head_sha,
            "--state",
            state.to_str().unwrap(),
            "--approval",
            approval.to_str().unwrap(),
            "--no-fetch",
        ])
        .env("PLANGRAPH_SPAWNER_CMD", &mock_redacted)
        .env("PYTHONPATH", repo_root().join("src"))
        .output()
        .unwrap();
    assert_eq!(out_redacted.status.code(), Some(1));
    assert!(!approval.exists());

    let approval_seats = tmp.path().join("approval-seats.txt");
    let mock_seats = write_mock_spawner(tmp.path(), &state, &log, "seats_envelope");
    let out_seats = Command::new(plangraph_bin())
        .args([
            "review",
            "--repo",
            work.to_str().unwrap(),
            "--base",
            &base_sha,
            "--head",
            &head_sha,
            "--state",
            state.to_str().unwrap(),
            "--approval",
            approval_seats.to_str().unwrap(),
            "--seats",
            "--no-fetch",
        ])
        .env("PLANGRAPH_SPAWNER_CMD", &mock_seats)
        .env("PYTHONPATH", repo_root().join("src"))
        .output()
        .unwrap();
    assert_eq!(
        out_seats.status.code(),
        Some(0),
        "stderr={}\nstdout={}",
        String::from_utf8_lossy(&out_seats.stderr),
        String::from_utf8_lossy(&out_seats.stdout)
    );
    let body = fs::read_to_string(&approval_seats).unwrap();
    assert!(body.contains(r#"harness=opencode files_read="src/lib.rs""#));
    assert!(body.contains(&format!("HEAD: {head_sha}\nVERDICT: PASS")));
}

#[test]
fn diff_only_accept_does_not_write_approval() {
    let (out, approval, _log, _tmp) =
        review_with_mode("diff_only", &[("f.rs", b"pub fn f() {}\n")]);
    assert_eq!(out.status.code(), Some(1));
    assert!(!approval.exists());
}

fn review_with_mode(
    mode: &str,
    files: &[(&str, &[u8])],
) -> (std::process::Output, PathBuf, PathBuf, TempDir) {
    review_with_options(mode, files, &[])
}

/// Run the review CLI against a fixture diff with any extra review options.
fn review_with_options(
    mode: &str,
    files: &[(&str, &[u8])],
    options: &[&str],
) -> (std::process::Output, PathBuf, PathBuf, TempDir) {
    let (tmp, work, _bare, base_sha) = init_repo_with_origin();
    git(&work, &["checkout", "-b", "feat"]);
    for (name, body) in files {
        fs::write(work.join(name), body).unwrap();
        git(&work, &["add", name]);
    }
    git(&work, &["commit", "-m", "f\n\nWriter: gemini run-1"]);
    let head_sha = git(&work, &["rev-parse", "HEAD"]);
    let state = tmp.path().join("state");
    let log = tmp.path().join("spawner.jsonl");
    let approval = tmp.path().join("approval.txt");
    let mock = write_mock_spawner(tmp.path(), &state, &log, mode);
    let out = Command::new(plangraph_bin())
        .args([
            "review",
            "--repo",
            work.to_str().unwrap(),
            "--base",
            &base_sha,
            "--head",
            &head_sha,
        ])
        .args([
            "--state",
            state.to_str().unwrap(),
            "--approval",
            approval.to_str().unwrap(),
            "--no-fetch",
        ])
        .env("PLANGRAPH_SPAWNER_CMD", &mock)
        .env("PYTHONPATH", repo_root().join("src"))
        .args(options)
        .output()
        .unwrap();
    (out, approval, log, tmp)
}

/// A split diff still delegates family selection for every part to spawner seats.
#[test]
fn split_review_requests_distinct_seats_for_every_part() {
    let body = format!("// {}\n", "a".repeat(260));
    let files = [("a.rs", body.as_bytes()), ("b.rs", body.as_bytes())];
    let (out, _, log, _tmp) = review_with_options("split_pair", &files, &["--seats"]);
    assert!(out.status.success(), "{out:?}");
    let rows: Vec<Value> = fs::read_to_string(log)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .filter(|row: &Value| row["verb"] == "spawn")
        .collect();
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert!(
        rows.iter().all(|row| row["seats_requested"] == true),
        "{rows:?}"
    );
}

#[test]
fn reply_without_head_line_is_not_a_pass() {
    let (out, approval, _log, _tmp) = review_with_mode("no_head", &[("f.rs", b"pub fn f() {}\n")]);
    assert_eq!(
        out.status.code(),
        Some(1),
        "stdout={}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(!approval.exists());
}

#[test]
fn route_without_legs_is_refused_before_any_seat() {
    let (out, approval, log, _tmp) = review_with_mode("null_leg", &[("f.rs", b"pub fn f() {}\n")]);
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("no eligible review legs"),
        "stderr={stderr}"
    );
    assert!(!approval.exists());
    assert!(!fs::read_to_string(&log).unwrap().contains("\"spawn\""));
}

#[test]
fn rename_old_path_is_in_a_group_like_the_spawner_lists_it() {
    let (tmp, work, _bare, _base) = init_repo_with_origin();
    git(&work, &["checkout", "-b", "feat"]);
    fs::create_dir_all(work.join("a")).unwrap();
    fs::create_dir_all(work.join("b")).unwrap();
    fs::create_dir_all(work.join("c")).unwrap();
    fs::write(work.join("a/old.rs"), format!("// {}\n", "r".repeat(260))).unwrap();
    git(&work, &["add", "."]);
    git(&work, &["commit", "-m", "old\n\nWriter: gemini run-1"]);
    let base = git(&work, &["rev-parse", "HEAD"]);
    git(&work, &["mv", "a/old.rs", "b/new.rs"]);
    fs::write(work.join("c/x.rs"), format!("// {}\n", "x".repeat(260))).unwrap();
    git(&work, &["add", "-A"]);
    git(&work, &["commit", "-m", "mv\n\nWriter: gemini run-2"]);
    let head = git(&work, &["rev-parse", "HEAD"]);
    let (out, log) = review_in_repo(&work, tmp.path(), &base, &head);
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let logged = fs::read_to_string(&log).unwrap();
    assert!(
        logged.contains("a/old.rs") && logged.contains("b/new.rs"),
        "{logged}"
    );
}

#[test]
fn dry_run_defers_binary_evidence_to_split_review() {
    let (tmp, work, _bare, base) = init_repo_with_origin();
    git(&work, &["checkout", "-b", "feat"]);
    let bytes: Vec<u8> = (0..2000u32)
        .map(|i| (i.wrapping_mul(2654435761) >> 13) as u8)
        .collect();
    fs::write(work.join("blob.bin"), bytes).unwrap();
    fs::write(work.join("small.rs"), "pub fn s() {}\n").unwrap();
    git(&work, &["add", "-A"]);
    git(&work, &["commit", "-m", "bin\n\nWriter: gemini run-1"]);
    let head = git(&work, &["rev-parse", "HEAD"]);
    let request = tmp.path().join("split-request.json");
    pg_worker_core::executable_test_support::write_private_executable(
        tmp.path().join("pg-spawnd"),
        "#!/bin/sh\ntest \"$1\" = review-parts || exit 2\ncat > \"$SPLIT_REQUEST\"\nprintf '%s\\n' '{\"status\":\"dry_run\",\"seats\":[]}'\n",
    );
    let path = std::env::join_paths(
        std::iter::once(tmp.path().to_path_buf())
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let approval = tmp.path().join("approval.txt");
    let out = Command::new(plangraph_bin())
        .args([
            "review",
            "--base",
            &base,
            "--head",
            &head,
            "--no-fetch",
            "--dry-run",
            "--seats",
        ])
        .arg("--repo")
        .arg(&work)
        .arg("--approval")
        .arg(&approval)
        .env("PATH", path)
        .env("PYTHONPATH", repo_root().join("src"))
        .env("XDG_STATE_HOME", tmp.path().join("state"))
        .env("SPLIT_REQUEST", &request)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let sent: Value = serde_json::from_slice(&fs::read(request).unwrap()).unwrap();
    assert_eq!(sent["dry_run"], true);
    assert_eq!(sent["card"]["review_parts"], true);
    assert_eq!(sent["card"]["diff_ref"]["base"], base);
    assert_eq!(sent["card"]["diff_ref"]["head"], head);
    assert!(!sent["prompt"]
        .as_str()
        .unwrap()
        .contains("GIT binary patch"));
    assert!(!approval.exists());
}

#[test]
fn single_writer_family_range_yields_one_seat_and_a_failing_group_blocks() {
    let (tmp, work, _bare, base_sha) = init_repo_with_origin();
    git(&work, &["checkout", "-b", "feat"]);
    for (name, trailer) in [
        ("a.rs", "Writer: gemini run-1"),
        ("b.rs", "Writer: gemini run-2"),
    ] {
        fs::write(work.join(name), "pub fn f() {}\n").unwrap();
        git(&work, &["add", name]);
        git(&work, &["commit", "-m", &format!("c\n\n{trailer}")]);
    }
    let head_sha = git(&work, &["rev-parse", "HEAD"]);
    let run = |mode: &str, dir: &str| {
        let root = tmp.path().join(dir);
        fs::create_dir_all(&root).unwrap();
        let state = root.join("state");
        let log = root.join("spawner.jsonl");
        let mock = write_mock_spawner(&root, &state, &log, mode);
        let out = Command::new(plangraph_bin())
            .args([
                "review",
                "--repo",
                work.to_str().unwrap(),
                "--base",
                &base_sha,
                "--head",
                &head_sha,
            ])
            .args(["--state", state.to_str().unwrap(), "--no-fetch"])
            .env("PLANGRAPH_SPAWNER_CMD", &mock)
            .env("PYTHONPATH", repo_root().join("src"))
            .output()
            .unwrap();
        let entries = fs::read_to_string(&log).unwrap().lines().count();
        (out, entries)
    };
    let (out, entries) = run("pass", "single");
    assert_eq!(entries, 2, "one route + one spawn for one family");
    assert!(String::from_utf8_lossy(&out.stdout).contains("seats=1 verdict=PASS"));

    // Add a second family: the combined verdict is ACCEPT only when every seat accepts.
    fs::write(work.join("c.rs"), "pub fn g() {}\n").unwrap();
    git(&work, &["add", "c.rs"]);
    git(&work, &["commit", "-m", "c\n\nWriter: gpt run-3"]);
    let head_sha = git(&work, &["rev-parse", "HEAD"]);
    let run_two = |mode: &str, dir: &str| {
        let root = tmp.path().join(dir);
        fs::create_dir_all(&root).unwrap();
        let state = root.join("state");
        let log = root.join("spawner.jsonl");
        let mock = write_mock_spawner(&root, &state, &log, mode);
        Command::new(plangraph_bin())
            .args([
                "review",
                "--repo",
                work.to_str().unwrap(),
                "--base",
                &base_sha,
                "--head",
                &head_sha,
            ])
            .args(["--state", state.to_str().unwrap(), "--no-fetch"])
            .env("PLANGRAPH_SPAWNER_CMD", &mock)
            .env("PYTHONPATH", repo_root().join("src"))
            .output()
            .unwrap()
    };
    let accepted = run_two("pass", "two-pass");
    assert!(String::from_utf8_lossy(&accepted.stdout).contains("seats=2 verdict=PASS"));
    let blocked = run_two("fail_openai_group", "two-fail");
    let text = String::from_utf8_lossy(&blocked.stdout);
    assert!(text.contains("verdict=REQUEST_CHANGES"), "{text}");
    assert_eq!(blocked.status.code(), Some(1));
}

#[test]
fn late_review_file_marks_a_missing_verdict() {
    check_late_verdict("completed", 0, "Reviewed the change", "MISSING");
}

#[test]
fn late_review_file_marks_a_failed_or_killed_run() {
    check_late_verdict("failed", 7, "VERDICT: REQUEST_CHANGES", "ERROR");
    check_late_verdict("killed", 137, "", "ERROR");
}

#[test]
fn late_review_file_preserves_a_request_for_changes() {
    check_late_verdict(
        "completed",
        0,
        "VERDICT: REQUEST_CHANGES",
        "REQUEST_CHANGES",
    );
}

fn check_late_verdict(status: &str, code: i32, answer: &str, expected: &str) {
    let state = tempfile::tempdir().unwrap();
    let head = "a".repeat(40);
    let run = state.path().join("runs/run-terminal");
    fs::create_dir_all(&run).unwrap();
    fs::write(
        run.join("record.json"),
        serde_json::json!({
            "run_id":"run-terminal", "status":status, "exit_code":code, "stdout_tail":answer,
        })
        .to_string(),
    )
    .unwrap();
    let output = Command::new(plangraph_bin())
        .args(["review", "--finish-seat"])
        .arg(state.path())
        .args([&head, "run-terminal", "0"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let artifact = fs::read_to_string(run.join("late-review.txt")).unwrap();
    assert_eq!(
        artifact,
        format!("RUN: run-terminal\nHEAD: {head}\nSTATUS: {status}\nVERDICT: {expected}\n")
    );
}

#[path = "review_cmd/late.rs"]
mod late;

#[test]
fn missing_bound_verdict_retries_once_and_reports_the_first_cause() {
    for (mode, reason) in [
        ("retry_wrong_head", "review_head_mismatch"),
        ("retry_auth", "auth_required"),
    ] {
        let (tmp, work, _, base) = init_repo_with_origin();
        fs::write(work.join("change.rs"), "pub fn change() {}\n").unwrap();
        git(&work, &["add", "change.rs"]);
        git(&work, &["commit", "-m", "change\n\nWriter: gemini run-1"]);
        let head = git(&work, &["rev-parse", "HEAD"]);
        let state = tmp.path().join("state");
        let log = tmp.path().join("spawner.jsonl");
        let mock = write_mock_spawner(tmp.path(), &state, &log, mode);
        let out = Command::new(plangraph_bin())
            .args(["review", "--repo"])
            .arg(&work)
            .args(["--base", &base, "--head", &head, "--no-fetch", "--state"])
            .arg(&state)
            .env("PLANGRAPH_SPAWNER_CMD", mock)
            .env("PYTHONPATH", repo_root().join("src"))
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success(),
            "{stdout}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(stdout.contains(reason), "{stdout}");
        if mode == "retry_auth" {
            assert!(stdout.contains("fixture-worker"), "{stdout}");
        }
        assert!(stdout.contains("leg=alternate"), "{stdout}");
        assert_eq!(
            fs::read_to_string(log)
                .unwrap()
                .matches("\"verb\": \"spawn\"")
                .count(),
            2
        );
    }
}
