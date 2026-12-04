#![cfg(target_os = "linux")]

use pg_worker_core::{cargo_build_target::Placement, fast_check_stamp, git_test_support};
use serde_json::{json, Value};
use std::{
    fs,
    os::unix::process::ExitStatusExt,
    path::{Path, PathBuf},
    process::{Command, Output},
};

const ORIGIN: &str = "https://example.invalid/demo/repo.git";
const SESSION: &str = "fixture-native-session";
const PROMPT: &str = "fixture prompt\n";
const ITEMS: [&str; 2] = ["demo:ONE", "demo:TWO"];

#[path = "batch_steps_native_e2e_fixture/providers.rs"]
mod providers;
#[path = "../../test_support/python.rs"]
mod test_python;

fn git(repo: &Path, args: &[&str]) -> String {
    let output = git_test_support::command(repo).args(args).output().unwrap();
    assert!(output.status.success(), "git {args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap().trim().into()
}

struct NativeFixture {
    state: tempfile::TempDir,
    run: PathBuf,
    tools: PathBuf,
    python: Command,
    args: Vec<String>,
}

impl NativeFixture {
    fn new() -> Self {
        let state = tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap();
        let root = state.path();
        let repo = root.join("repo");
        fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-qb", "main"]);
        git(&repo, &["commit", "--allow-empty", "-qm", "fixture base"]);
        let base = git(&repo, &["rev-parse", "HEAD"]);
        git(&repo, &["remote", "add", "origin", ORIGIN]);
        git(root, &["clone", "--bare", "repo", "mirror.git"]);
        let tools = root.join("bin");
        fs::create_dir(&tools).unwrap();
        let python = test_python::command();
        providers::install(&tools, Path::new(python.get_program()));
        let provider = tools.join("provider");
        let path = format!("{}:/usr/bin:/bin", tools.display());
        let run = root.join("runs/run-fixture");
        fs::create_dir_all(&run).unwrap();
        let record_path = run.join("record.json");
        let request = run.join("native-request.json");
        let steps = run.join("steps.json");
        let brief = root.join("brief.md");
        fs::write(&brief, PROMPT).unwrap();
        let record = json!({"run_id":"run-fixture", "run_kind":"native-codex", "host":"fixture",
            "status":"running", "repo":repo, "role":"implement", "started":1, "tool_path":path,
            "base_ref":"refs/heads/main", "item_key":ITEMS[0]});
        let placement = root.join("cargo");
        fs::create_dir(&placement).unwrap();
        fs::write(&record_path, record.to_string()).unwrap();
        fs::write(&request, json!({"record_path":record_path, "record":record,
            "prompt":PROMPT, "cargo_build":Placement::legacy(placement),
            "card":{"base_ref":"refs/heads/main", "lane_admitted":true, "item_keys":ITEMS,
                "review_leg":"claude-sonnet-5-5-high", "review_override_reason":"offline fixture reviewer",
                "push_ref":"refs/heads/lane/fixture", "batch_steps":{"batch_key":"batch-1",
                    "repo":"demo/repo", "origin":ORIGIN, "base":base,
                    "ci_class_command":provider,"train_join_command":provider}}}).to_string()).unwrap();
        let args = [
            ("--repo", repo.to_str().unwrap()),
            ("--batch-key", "batch-1"),
            ("--item", ITEMS[0]),
            ("--item", ITEMS[1]),
            ("--base", &base),
            ("--brief", brief.to_str().unwrap()),
            ("--steps", steps.to_str().unwrap()),
            ("--request", request.to_str().unwrap()),
            ("--ci-class-command", provider.to_str().unwrap()),
            ("--train-join-command", provider.to_str().unwrap()),
        ]
        .into_iter()
        .flat_map(|(flag, value)| [flag.into(), value.into()])
        .collect();
        Self {
            state,
            run,
            tools,
            python,
            args,
        }
    }

    fn run(&self) -> Output {
        let daemon = Path::new(env!("CARGO_BIN_EXE_pg-spawnd"))
            .canonicalize()
            .unwrap();
        let mut command = Command::new(&daemon);
        command.env_clear();
        git_test_support::configure(&mut command, self.state.path());
        let python_path = self
            .python
            .get_envs()
            .find_map(|(key, value)| (key == "PYTHONPATH").then_some(value).flatten())
            .unwrap();
        command
            .env("PATH", format!("{}:/usr/bin:/bin", self.tools.display()))
            .env("GIT_ALLOW_PROTOCOL", "file")
            .env("PLANGRAPH_SPAWN_STATE", self.state.path())
            .env("PLANGRAPH_HOST_NAME", "fixture")
            .env("PG_SPAWND_PYTHON", self.python.get_program())
            .env("PYTHONPATH", python_path)
            .env(
                "PLANGRAPH_NATIVE_REVIEW_CLI",
                json!([self.tools.join("review")]).to_string(),
            )
            .env("FIXTURE_DAEMON", daemon)
            .arg("batch-steps")
            .args(&self.args)
            .output()
            .unwrap()
    }

    fn record(&self) -> Value {
        serde_json::from_slice(&fs::read(self.run.join("record.json")).unwrap()).unwrap()
    }

    fn steps(&self) -> PathBuf {
        self.run.join("steps.json")
    }

    fn rows(&self) -> Vec<Value> {
        let steps: Value = serde_json::from_slice(&fs::read(self.steps()).unwrap()).unwrap();
        steps["rows"].as_array().unwrap().clone()
    }

    fn events(&self) -> Vec<Value> {
        fs::read_to_string(self.state.path().join("events"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

#[test]
fn native_batch_steps_replays_join_after_write_review_and_fix() {
    let fixture = NativeFixture::new();
    let interrupted = fixture.run();
    assert_eq!(
        interrupted.status.signal(),
        Some(libc::SIGKILL),
        "{interrupted:?}\n{}",
        fs::read_to_string(fixture.run.join("native.log")).unwrap_or_default()
    );
    let prefix = fixture.rows();
    assert_eq!(
        prefix
            .iter()
            .map(|row| row["step"]["type"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "claim",
            "worktree",
            "write",
            "fast_checks",
            "review",
            "fix",
            "fast_checks",
            "review",
            "push",
            "ci_class"
        ]
    );
    let step = |index: usize| &prefix[index]["step"];
    let written = &step(2)["result"]["output"]["head"];
    let fixed = &step(5)["result"]["output"]["head"];
    assert_ne!(written, fixed);
    assert_eq!(step(2)["result"]["output"]["session"], SESSION);
    assert_eq!(step(4)["head"], *written);
    assert_eq!(
        step(4)["result"]["output"],
        json!({"verdict":"request_changes", "review":"run-reviewfirst"})
    );
    assert_eq!(step(5)["session"], SESSION);
    assert_eq!(step(5)["review"], "run-reviewfirst");
    assert_eq!(step(7)["head"], *fixed);
    assert_eq!(
        step(7)["result"]["output"],
        json!({"verdict":"accept", "review":"run-reviewfixed"})
    );
    assert_eq!(step(8)["head"], *fixed);
    assert_eq!(
        step(9)["result"]["output"],
        json!({"classification":"green", "run":314, "attempt":2})
    );
    for (index, head) in [(3, written), (6, fixed)] {
        let stamp = step(index)["result"]["output"]["stamp"].as_str().unwrap();
        let text = fs::read_to_string(stamp).unwrap();
        assert!(fast_check_stamp::text_is_green(
            &text,
            head.as_str().unwrap()
        ));
    }

    let resumed = fixture.run();
    assert!(resumed.status.success(), "{resumed:?}");
    let receipt = json!({"batch_key":"batch-1", "steps":fixture.steps(),
        "outcome":"joined", "train":"fixture-train", "manifest":"fixture-manifest"});
    assert_eq!(
        serde_json::from_slice::<Value>(&resumed.stdout).unwrap(),
        receipt
    );
    let rows = fixture.rows();
    assert_eq!(rows.len(), prefix.len() + 1);
    assert_eq!(&rows[..prefix.len()], prefix);
    let join = &rows.last().unwrap()["step"];
    assert_eq!(join["type"], "train_join");
    assert_eq!(join["head"], *fixed);
    assert_eq!(
        join["result"]["output"],
        json!({"train":"fixture-train", "manifest":"fixture-manifest"})
    );
    let events = fixture.events();
    let names: Vec<_> = events
        .iter()
        .map(|event| event["event"].as_str().unwrap())
        .filter(|event| !matches!(*event, "heartbeat" | "journal"))
        .collect();
    assert_eq!(
        names,
        [
            "claim", "write", "checks", "review", "fix", "checks", "review", "push", "pr", "ci",
            "join", "join"
        ]
    );
    let calls = |name| {
        events
            .iter()
            .filter(|event| event["event"] == name)
            .collect::<Vec<_>>()
    };
    assert_eq!(calls("journal").len(), rows.len() * ITEMS.len());
    let journal = calls("journal");
    let (chunks, rest) = journal.as_chunks::<{ ITEMS.len() }>();
    assert!(rest.is_empty());
    for (index, entries) in chunks.iter().enumerate() {
        for (entry, item) in entries.iter().zip(ITEMS) {
            assert_eq!(entry["row"]["batch_key"], item);
            assert_eq!(entry["row"]["attempt"], index + 1);
            assert_eq!(entry["row"]["stage"], rows[index]["step"]["type"]);
        }
    }
    assert_eq!(
        calls("checks")
            .iter()
            .map(|call| &call["head"])
            .collect::<Vec<_>>(),
        [written, fixed]
    );
    let worktree = fixture.run.join("worktree");
    let lane = "refs/heads/lane/fixture";
    let fixed_sha = fixed.as_str().unwrap();
    let receipt_ref = fast_check_stamp::local_receipt_ref(fixed_sha);
    let receipt_oid = git(&worktree, &["rev-parse", &receipt_ref]);
    let designated = fast_check_stamp::receipt_ref_for(lane);
    assert_eq!(
        calls("push")[0]["argv"],
        json!([
            "--no-replace-objects",
            "push",
            "--atomic",
            "--no-follow-tags",
            format!("--force-with-lease={designated}:"),
            "origin",
            format!("{fixed_sha}:{lane}"),
            format!("{receipt_oid}:{designated}")
        ])
    );
    assert_eq!(
        fs::read_to_string(worktree.join("writer.txt")).unwrap(),
        "corrected\n"
    );
    assert_eq!(
        calls("ci")[0]["request"],
        json!({"repo":"demo/repo", "head":fixed, "pr":17})
    );
    let joins = calls("join");
    assert_eq!(joins[0], joins[1]);
    assert_eq!(
        joins[0]["request"],
        json!({"repo":"demo/repo", "batch_key":"batch-1", "head":fixed,"pr":17,"run":314,"attempt":2})
    );
    assert_eq!(joins[0]["key"].as_str().unwrap().len(), 64);
    let record = fixture.record();
    assert_eq!(record["session_id"], SESSION);
    assert_eq!(record["status"], "completed");
    assert_eq!(record["final_head"], *fixed);
    assert_eq!(
        record["reviews"][1]["head_acceptance"]["seat_runs"],
        json!(["run-reviewfixed"])
    );

    let repeated = fixture.run();
    assert!(repeated.status.success(), "{repeated:?}");
    assert_eq!(repeated.stdout, resumed.stdout);
    assert_eq!(fixture.events(), events);
    assert_eq!(fixture.rows(), rows);
    assert_eq!(fixture.record(), record);
}
