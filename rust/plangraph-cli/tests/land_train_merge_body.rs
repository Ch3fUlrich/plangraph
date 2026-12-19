#![cfg(unix)]

#[path = "land_train_merge_body/bindings.rs"]
mod bindings;
#[path = "../../test_support/python.rs"]
mod test_python;

use bindings::assert_refused;
use plangraph_cli::land::{
    build::{build, BuildInput},
    train::{Manifest, Parent, PartIn, PartReceipt},
};
use serde_json::{json, Value};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(repo)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
        .env("GIT_COMMITTER_NAME", "Fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{args:?}: {}", stderr(&output));
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn run_id(pr: u64, key: &str) -> String {
    let suffix: String = key.chars().filter(char::is_ascii_alphanumeric).collect();
    format!("run-p{pr}{suffix}")
}

struct Fixture {
    dir: tempfile::TempDir,
    repo: PathBuf,
    manifest: Manifest,
    runs: Value,
}

impl Fixture {
    fn new() -> Self {
        Self::with_keys(&[&["A", "B"], &["B", "C"]])
    }

    fn with_keys(keys_by_part: &[&[&str]]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(
            &repo,
            &[
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "base\n\nPlan-Item: demo:BASE",
            ],
        );
        let base = git(&repo, &["rev-parse", "HEAD"]);
        git(&repo, &["switch", "-q", "-c", "parts"]);
        let mut parts: Vec<PartIn> = Vec::new();
        let mut runs = json!({});
        for (index, keys) in keys_by_part.iter().copied().enumerate() {
            let pr = index as u64 + 1;
            let file = format!("part-{pr}");
            fs::write(repo.join(&file), "content\n").unwrap();
            git(&repo, &["add", &file]);
            let mut message = format!("part {pr}");
            for key in keys {
                message.push_str(&format!("\n\nPlan-Item: demo:{key}"));
            }
            git(&repo, &["commit", "-q", "-m", &message]);
            let head = git(&repo, &["rev-parse", "HEAD"]);
            for key in keys {
                let run = run_id(pr, key);
                let key = format!("demo:{key}");
                write_seat(dir.path(), &run, &key, &head);
                let part = runs
                    .as_object_mut()
                    .unwrap()
                    .entry(pr.to_string())
                    .or_insert(json!({}));
                part[&key] = json!(run);
            }
            parts.push(PartIn {
                pr,
                own_base: None,
                receipt: PartReceipt {
                    head: head.clone(),
                    run_id: run_id(pr, keys[0]),
                    writer_run_id: None,
                },
                head,
                parent: (pr == 2).then(|| Parent {
                    pr: 1,
                    head: parts[0].head.clone(),
                }),
            });
        }
        let manifest = build(&BuildInput {
            repo: &repo,
            build: "fixture".into(),
            base,
            parts,
            attributes: String::new(),
            cap: None,
            resolutions: vec![],
            protected: vec![],
        })
        .unwrap()
        .manifest
        .unwrap();
        Self {
            dir,
            repo,
            manifest,
            runs,
        }
    }

    fn command(&self, check: Option<&Path>) -> Output {
        self.run(check, Some(&self.runs))
    }

    fn run(&self, check: Option<&Path>, review_runs: Option<&Value>) -> Output {
        let root = self.dir.path();
        let manifest = root.join("manifest.json");
        let encoded = serde_json::to_vec(&self.manifest).unwrap();
        fs::write(&manifest, &encoded).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_plangraph"));
        let python = test_python::command();
        command
            .env("PG_SPAWND_PYTHON", python.get_program())
            .envs(
                python
                    .get_envs()
                    .filter_map(|(key, value)| value.map(|value| (key, value))),
            )
            .args(["land-train", "merge-body", "--repo"])
            .arg(&self.repo)
            .arg("--manifest")
            .arg(&manifest)
            .arg("--seat-records")
            .arg(self.dir.path().join("records"));
        if let Some(review_runs) = review_runs {
            let path = root.join("review-runs.json");
            fs::write(&path, serde_json::to_vec(review_runs).unwrap()).unwrap();
            command.arg("--review-runs").arg(path);
        }
        if let Some(body) = check {
            command.arg("--check").arg(body);
        }
        let output = command.output().unwrap();
        assert_eq!(fs::read(manifest).unwrap(), encoded);
        output
    }
}

fn write_seat(root: &Path, run: &str, key: &str, head: &str) {
    let root = root.join("records");
    let host = root.join("fixture");
    let run_path = host.join(run);
    fs::create_dir_all(&run_path).unwrap();
    for dir in [&root, &host, &run_path] {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let record = run_path.join("record.json");
    fs::write(
        &record,
        json!({
            "run_id": run, "host": "fixture", "item_key": key, "role": "review",
            "status": "completed", "exit_code": 0, "served_model": "gemini-test",
            "finish_reason": "stop", "attempts": [{}], "head_sha": head,
            "completion": {"head_sha": head}, "stdout_tail": "TEST_GAMING: no\nVERDICT: PASS\n",
        })
        .to_string(),
    )
    .unwrap();
    fs::set_permissions(record, fs::Permissions::from_mode(0o600)).unwrap();
}

#[test]
fn merge_body_citations_are_counted_for_each_item_and_part_by_the_keeper() {
    let fixture = Fixture::new();
    let output = fixture.command(None);
    assert!(output.status.success(), "{}", stderr(&output));
    let body = String::from_utf8(output.stdout).unwrap();
    let [first, second] = fixture.manifest.parts.as_slice() else {
        panic!("two parts")
    };
    assert_eq!(
        body,
        format!(
            "Plan-Item: demo:A\nPlan-Item: demo:B\nPlan-Item: demo:C\n\
             Review-Run: demo:A run-p1A {a}\nReview-Run: demo:B run-p1B {a}\n\
             Review-Run: demo:B run-p2B {b}\nReview-Run: demo:C run-p2C {b}\n",
            a = first.head,
            b = second.head,
        )
    );

    let body_path = fixture.dir.path().join("body");
    fs::write(&body_path, &body).unwrap();
    let checked = fixture.command(Some(&body_path));
    assert!(checked.status.success(), "{}", stderr(&checked));

    assert_keeper_citations(
        &fixture,
        &body,
        &json!({
            "demo:A": {(&first.head): ["run-p1A"]},
            "demo:B": {(&first.head): ["run-p1B"], (&second.head): ["run-p2B"]},
            "demo:C": {(&second.head): ["run-p2C"]},
        }),
    );
}

fn assert_keeper_citations(fixture: &Fixture, body: &str, expected: &Value) {
    let body_path = fixture.dir.path().join("body-under-test");
    fs::write(&body_path, body).unwrap();
    // An unreferenced commit object gives the keeper real ancestry without landing anything.
    let train_head = &fixture.manifest.train_sha;
    let tree = git(
        &fixture.repo,
        &["rev-parse", &format!("{train_head}^{{tree}}")],
    );
    let merge = git(
        &fixture.repo,
        &[
            "commit-tree",
            &tree,
            "-p",
            &fixture.manifest.base,
            "-p",
            train_head,
            "-m",
            &format!("Fixture train\n\n{body}"),
        ],
    );
    let parser = r#"
import json, sys
from pathlib import Path
from plangraph.keeper.evidence_git import GitAdapter, plan_items
from plangraph.keeper.evidence_spawner import SpawnerRecordAdapter
from plangraph.keeper.store_merge_locks import require_train_review
from plangraph.keeper.store_runs import RunsMixin, _REVIEW_RUN

repo, records, path, merge, expected = sys.argv[1:]
expected = json.loads(expected)
body = Path(path).read_text()
assert plan_items('Fixture train\n\n' + body) == sorted(expected)
assert all(_REVIEW_RUN.fullmatch(line) for line in body.splitlines() if line.startswith('Review-Run:'))

class Reader(RunsMixin):
    def _adapter(self, name):
        assert name == 'git'
        return GitAdapter({'demo': repo})

    def _merge_project(self, item):
        return 'demo'

for key, parts in expected.items():
    assert Reader()._merged_cited_parts({'key': key, '_close_head': merge}, [merge]) == {merge: parts}
    for head, ids in parts.items():
        require_train_review(SpawnerRecordAdapter(records), key, head, ids[0])
"#;
    let parsed = test_python::command()
        .args(["-c", parser])
        .arg(&fixture.repo)
        .arg(fixture.dir.path().join("records"))
        .arg(body_path)
        .args([&merge, &expected.to_string()])
        .output()
        .unwrap();
    assert!(parsed.status.success(), "{}", stderr(&parsed));
}

#[test]
fn merge_body_without_mapping_uses_the_single_key_ready_receipt() {
    let mut fixture = Fixture::with_keys(&[&["single-Key_1.2"]]);
    let output = fixture.run(None, None);
    assert!(output.status.success(), "{}", stderr(&output));
    let body = String::from_utf8(output.stdout).unwrap();
    let part = &fixture.manifest.parts[0];
    assert_eq!(
        body,
        format!(
            "Plan-Item: demo:single-Key_1.2\nReview-Run: demo:single-Key_1.2 {} {}\n",
            part.receipt.run_id, part.head,
        )
    );
    assert_keeper_citations(
        &fixture,
        &body,
        &json!({"demo:single-Key_1.2": {(&part.head): [&part.receipt.run_id]}}),
    );
    let body_path = fixture.dir.path().join("body-under-test");
    let checked = fixture.run(Some(&body_path), None);
    assert!(checked.status.success(), "{}", stderr(&checked));

    fixture.manifest.parts[0].receipt.head = fixture.manifest.base.clone();
    assert_refused(fixture.run(None, None), "receipt: part #1");
    assert_refused(fixture.run(Some(&body_path), None), "receipt: part #1");
    assert_refused(Fixture::new().run(None, None), "has no seat run for demo:A");
}

#[test]
fn merge_body_refuses_non_ascii_keeper_keys() {
    let fixture = Fixture::with_keys(&[&["Café"]]);
    assert_refused(fixture.command(None), "needs a qualified Plan-Item");
}

#[test]
fn merge_body_refuses_a_base_outside_train_ancestry() {
    let mut fixture = Fixture::new();
    let base = &fixture.manifest.base;
    let tree = git(&fixture.repo, &["rev-parse", &format!("{base}^{{tree}}")]);
    fixture.manifest.base = git(
        &fixture.repo,
        &[
            "commit-tree",
            &tree,
            "-p",
            base,
            "-m",
            "Unrelated base advance",
        ],
    );
    assert_refused(fixture.command(None), "is not an ancestor of train head");
}

#[test]
fn merge_body_refuses_missing_citations_and_unwitnessed_or_invalid_parts() {
    let mut fixture = Fixture::new();
    let body = fixture.dir.path().join("body");
    let generated = fixture.command(None);
    assert!(generated.status.success(), "{}", stderr(&generated));
    let generated = String::from_utf8(generated.stdout).unwrap();
    let missing = generated
        .lines()
        .filter(|line| !line.starts_with("Review-Run: demo:C "))
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(&body, missing).unwrap();
    assert_refused(fixture.command(Some(&body)), "Review-Run: demo:C");
    let citation = generated
        .lines()
        .find(|line| line.starts_with("Review-Run: demo:C "))
        .unwrap();
    fs::write(&body, format!("{generated}{citation}\n")).unwrap();
    assert_refused(fixture.command(Some(&body)), "duplicate Review-Run: demo:C");
    fs::write(&body, format!("{generated}Plan-Item: demo:EXTRA\n")).unwrap();
    assert_refused(fixture.command(Some(&body)), "demo:EXTRA");
    fs::write(
        &body,
        generated.replace(
            &format!("run-p2C {}", fixture.manifest.parts[1].head),
            &format!("run-p2C {}", fixture.manifest.parts[0].head),
        ),
    )
    .unwrap();
    assert_refused(fixture.command(Some(&body)), "Review-Run: demo:C");

    fixture.runs["2"]["demo:C"] = json!("run-p2B");
    assert_refused(fixture.command(None), "record identity mismatch");
    write_seat(
        fixture.dir.path(),
        "run-wronghead",
        "demo:C",
        &fixture.manifest.parts[0].head,
    );
    fixture.runs["2"]["demo:C"] = json!("run-wronghead");
    assert_refused(fixture.command(None), "review diff head mismatch");
    fixture.runs["2"]["demo:C"] = json!("run-absent");
    assert_refused(fixture.command(None), "missing or ambiguous record");
    fixture.runs["2"].as_object_mut().unwrap().remove("demo:C");
    assert_refused(fixture.command(None), "demo:C");
    fixture.manifest.parts[1].head = "main".into();
    assert_refused(fixture.command(None), "invalid part head");
    fixture.manifest.parts[1].head = "f".repeat(40);
    assert_refused(fixture.command(None), "invalid part head");
}
