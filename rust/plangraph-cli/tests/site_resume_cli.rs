//! `plangraph resume-digest --role` through the binary: snapshot from `--snapshot`, project
//! from the site config, Git for `--tree`, watcher outcomes for `--job`, and one record.
#![cfg(unix)]
use serde_json::json;
use std::fs;
use std::process::Command;

/// Render the role page while Git reads fixed-pattern defaults from the fixture home.
#[test]
fn the_role_page_has_keeper_git_and_waits_sections() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    let now = chrono::Utc::now();
    let iso = |minutes: i64| {
        (now - chrono::Duration::minutes(minutes))
            .format("%Y-%m-%dT%H:%M:%SZ")
            .to_string()
    };
    fs::write(
        p.join("snapshot.json"),
        json!({"generated": iso(5), "items": [
            {"key": "proj:HELD", "project": "proj", "kind": "lane", "state": "claimed",
             "claimed_by": "w-0007", "priority": 3, "updated_at": iso(10), "lease_until": iso(1)},
            {"key": "proj:NEXT", "project": "proj", "kind": "lane", "state": "open",
             "priority": 5, "title": "next one", "depends_on": []}]})
        .to_string(),
    )
    .unwrap();
    fs::write(p.join("site.toml"), "[resume.projects]\nw = \"proj\"\n").unwrap();
    let tree = p.join("tree");
    fs::create_dir_all(&tree).unwrap();
    let git = Command::new("git")
        .arg("-C")
        .arg(&tree)
        .args(["init", "-q", "-b", "main"])
        .status()
        .unwrap();
    assert!(git.success());
    let git = |args: &[&str], historical: bool| {
        let mut command = Command::new("git");
        if historical {
            command
                .env("GIT_AUTHOR_DATE", "2000-01-01T12:00:00Z")
                .env("GIT_COMMITTER_DATE", "2000-01-01T12:00:00Z");
        }
        let out = command
            .current_dir(&tree)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    };
    fs::write(tree.join("legacy.py"), "one\ntwo\nthree\n").unwrap();
    git(&["add", "legacy.py"], true);
    git(&["commit", "-qm", "historical fixture"], true);
    fs::write(tree.join("legacy.py"), "one\ntwo").unwrap();
    git(&["add", "legacy.py"], false);
    git(&["commit", "-qm", "fixture"], false);
    fs::write(tree.join("dirty.py"), "untracked\n").unwrap();
    let job = p.join("job");
    fs::create_dir_all(job.join("watchers/push")).unwrap();
    fs::write(
        job.join("watchers/push/request.toml"),
        "argv = ['false']\ncwd = '/'\n",
    )
    .unwrap();
    let inbox = p.join(".local/state/plangraph/oversight/inbox/overseer/open");
    fs::create_dir_all(&inbox).unwrap();
    let id = "F-fixture-ready";
    fs::write(
        inbox.join(format!("{id}.json")),
        json!({
            "schema":1, "id":id, "check":"pr.ready", "key":"pr.ready:fixture",
            "host":"fixture", "to":["overseer"], "severity":"WARN", "state":"open",
            "first_seen":iso(60), "last_seen":iso(1), "count":1, "reopened":0,
            "summary":"READY fixture: merge?", "evidence":{}, "suggest":""
        })
        .to_string(),
    )
    .unwrap();
    fs::write(p.join(".gitconfig"), "[grep]\npatternType = fixed\n").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_plangraph"))
        .args(["resume-digest", "--role", "w", "--snapshot"])
        .arg(p.join("snapshot.json"))
        .arg("--tree")
        .arg(&tree)
        .arg("--job")
        .arg(&job)
        .env("HOME", p)
        .env("XDG_STATE_HOME", p.join("state"))
        .env("PLANGRAPH_SITE_CONFIG", p.join("site.toml"))
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let lines: Vec<&str> = stdout.lines().collect();
    assert!(
        lines[0].starts_with("== Keeper snapshot 5m old"),
        "{stdout}"
    );
    assert!(
        lines.contains(&"held by w (claimed, in_review): 1"),
        "{stdout}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("  proj:HELD claimed 10m lease EXPIRED p3")),
        "{stdout}"
    );
    assert!(
        lines.contains(&"ready in proj (top 1 of 1, 1 open):"),
        "{stdout}"
    );
    assert!(lines.contains(&"  p5 proj:NEXT next one"), "{stdout}");
    assert!(
        lines.contains(&"== Git 1 tree(s), last 3 commits"),
        "{stdout}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.contains(": main | no origin/main | dirty 1")),
        "{stdout}"
    );
    let python_rows: Vec<_> = lines
        .iter()
        .filter(|line| line.starts_with("  PYTHON "))
        .collect();
    assert_eq!(python_rows.len(), 2, "{stdout}");
    assert!(python_rows[0].ends_with(" lines=3"), "{stdout}");
    assert!(python_rows[1].ends_with(" lines=2"), "{stdout}");
    let waits = lines.iter().position(|l| *l == "== Waits").expect(&stdout);
    assert!(lines[waits + 1].starts_with("push: pending"), "{stdout}");
    assert!(lines.contains(&"== Oversight"));
    assert!(lines.contains(&"READY fixture: merge?"));
    let log = fs::read_to_string(p.join("state/plangraph/site-commands.jsonl")).unwrap();
    assert!(
        log.contains("\"command\":\"resume-digest\"") && log.contains("\"EXPIRED\""),
        "{log}"
    );
}

#[test]
fn a_missing_role_is_a_usage_error() {
    let dir = tempfile::tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_plangraph"))
        .args(["resume-digest", "--project", "x"])
        .env("HOME", dir.path())
        .env("XDG_STATE_HOME", dir.path().join("state"))
        .env("PLANGRAPH_SITE_CONFIG", dir.path().join("absent.toml"))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("usage: plangraph resume-digest --role ROLE")
    );
}
