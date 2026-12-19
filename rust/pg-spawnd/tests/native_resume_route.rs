//! The target-host control route resumes a native writer without a model seat.
#![cfg(unix)]

#[path = "common/binary.rs"]
mod binary;
#[path = "native_writer_fixture/codex.rs"]
mod codex_fixture;
#[path = "native_resume_route/fresh.rs"]
mod fresh_route;
#[path = "native_writer_fixture/review_transport.rs"]
mod review_transport;
#[path = "../../test_support/python.rs"]
mod test_python;

use pg_worker_core::{executable_test_support::write_executable, git_test_support};
use serde_json::{json, Value};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const RUN: &str = "run-fixround";

/// Register the managed review interpreter for the fixture's owning host.
fn write_review_registry(home: &Path, repo: &Path, interpreter: &Path) {
    let config = home.join(".config/plangraph");
    fs::create_dir_all(&config).unwrap();
    fs::create_dir_all(repo.join("src")).unwrap();
    let data = json!({
        "version":1, "self":"fixture-host",
        "hosts":[{
            "id":"fixture-host", "aliases":[], "transport":"local", "os":"linux",
            "state_dir":home.join("state"), "roles":["implement","review"],
            "caps":{"max_runs":10,"max_writers":1,"max_seats":2,"max_sessions":1,"mem_floor_mb":1000},
            "warmup":{"warmup_s":1,"ramp_mb":{}}, "session_mb":1000,
            "repos":{"plangraph":{
                "root":repo,"remote":"origin","worktrees_root":home.join("trees"),
                "python":interpreter,"import_roots":["src"],"cache_env":{},
            }},
        }],
    });
    pg_worker_core::hosts::HostRegistry::from_json_str(&data.to_string()).unwrap();
    fs::write(config.join("hosts.json"), data.to_string()).unwrap();
}

fn git(path: &Path, args: &[&str]) -> String {
    let output = git_test_support::command(path).args(args).output().unwrap();
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().into()
}

struct Fixture {
    root: tempfile::TempDir,
    repo: PathBuf,
    directory: PathBuf,
    spawnd: &'static str,
}

impl Fixture {
    fn new() -> Self {
        let fixture = Self::prepare();
        let output = fixture.fresh(fixture.command(), true);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let admitted = fixture.record();
        assert_eq!(admitted["status"], "completed", "{admitted:#}");
        assert_eq!(admitted["session_id"], "fixture-session", "{admitted:#}");
        fixture.expire_start_window();
        fixture
    }

    /// Model a resume after any fixture start window has elapsed.
    fn expire_start_window(&self) {
        let stamp = self.root.path().join("state/last-codex-writer-start");
        if stamp.exists() {
            fs::remove_file(stamp).unwrap();
        }
    }

    /// Set up the repository and host before the first native writer turn.
    fn prepare() -> Self {
        let spawnd = binary::spawnd();
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("repo");
        let remote = root.path().join("remote.git");
        fs::create_dir(&repo).unwrap();
        git(root.path(), &["init", "--bare", remote.to_str().unwrap()]);
        git(&repo, &["init", "-b", "main"]);
        git(&repo, &["commit", "--allow-empty", "-m", "base"]);
        git(
            &repo,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        git(&repo, &["push", "origin", "main"]);

        let bin = root.path().join("bin");
        fs::create_dir(&bin).unwrap();
        std::os::unix::fs::symlink(spawnd, bin.join("pg-spawnd")).unwrap();
        write_executable(bin.join("codex"), codex_fixture::CODEX);
        write_executable(
            bin.join("df"),
            "#!/bin/sh\nprintf 'fixture 0 0 10485760 0%% /\\n'\n",
        );
        write_executable(
            bin.join("plangraph"),
            format!(
                "#!/bin/sh\n{}",
                include_str!("fixtures/fake-plangraph-fast-checks.txt")
            ),
        );
        fs::write(
            root.path().join("review.py"),
            r#"import json, sys
card = json.loads(sys.argv[sys.argv.index('--card') + 1])
head = card['diff_ref']['head']
text = f'FILES READ: writer.txt\nTESTS: cargo test -p fixture — 1 passed\nHEAD: {head}\nVERDICT: ACCEPT\n'
print(json.dumps(dict(run_id='run-review', status='completed', head_sha=head, host='fixture-review',
                      overflow_remote=True, item_key=card['item_key'], stdout_tail=text,
                      chosen_leg=dict(id='claude-sonnet-5-5-high', harness='claude', tool_mode='tools'))))
"#,
        )
        .unwrap();
        let directory = root.path().join("state/runs").join(RUN);
        fs::create_dir_all(&directory).unwrap();
        fs::create_dir(root.path().join("build-mount")).unwrap();
        let interpreter = review_transport::install(root.path());
        write_review_registry(root.path(), &repo, &interpreter);
        Self {
            root,
            repo,
            directory,
            spawnd,
        }
    }

    /// Launch the writer with either the explicit legacy pin or ordinary route preview.
    fn fresh(&self, mut command: Command, pinned: bool) -> std::process::Output {
        let record = json!({
            "run_id": RUN, "host": "fixture-host", "status": "running",
            "started": chrono::Utc::now().timestamp_millis() as f64 / 1000.0,
            "run_kind": "native-codex", "role": "implement", "repo": self.repo,
            "item_key": "demo:FIXTURE",
            "base_ref": "refs/heads/main", "tool_path": self.tool_path(),
            "review_dir": self.directory.join("reviews"),
        });
        let mut saved = json!({
            "record_path": self.directory.join("record.json"),
            "record": record, "prompt": "brief marker",
            "card": {
                "item_key": "demo:FIXTURE",
                "item_keys": ["demo:FIXTURE"],
                "lane_admitted": true,
                "base_reason": "Exercise resume from the fixture's main branch",
            },
        });
        if pinned {
            saved["card"]["review_leg"] = json!("claude-sonnet-5-5-high");
            saved["card"]["review_override_reason"] = json!("D-6550 fixture review");
        }
        if self.repo.join("tools/preflight.py").is_file() {
            saved["card"]["files"] = json!(["writer.txt"]);
        }
        let request = self.directory.join("native-request.json");
        fs::write(&request, saved.to_string()).unwrap();
        command.arg("native-writer").arg(request).output().unwrap()
    }

    fn tool_path(&self) -> String {
        format!("{}:/usr/bin:/bin", self.root.path().join("bin").display())
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(self.spawnd);
        cmd.env_clear()
            .env("PATH", self.tool_path())
            .env("HOME", self.root.path())
            .env("PG_TEST_BUILD_MOUNT", self.root.path().join("build-mount"))
            .env(
                "PYTHONPATH",
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../../src"),
            )
            .env("PLANGRAPH_HOST_NAME", "fixture-host")
            .env(
                "PLANGRAPH_NATIVE_REVIEW_CLI",
                json!(["python3", self.root.path().join("review.py")]).to_string(),
            );
        git_test_support::configure(&mut cmd, self.root.path());
        cmd
    }

    fn record(&self) -> Value {
        serde_json::from_slice(&fs::read(self.directory.join("record.json")).unwrap()).unwrap()
    }

    fn request(&self) -> Value {
        let record = self.record();
        json!({
            "host": record["host"], "session_id": record["session_id"], "cwd": record["cwd"],
            "final_head": record["final_head"], "resume_number": 0,
            "prompt": "brief marker external fix",
        })
    }

    fn resume(&self, body: &Value) -> Value {
        self.resume_with(self.command(), body)
    }

    /// Send resume pins through the real target-host control route.
    fn resume_with(&self, mut command: Command, body: &Value) -> Value {
        let mut child = command
            .args(["resume-local", RUN, "--state"])
            .arg(self.root.path().join("state"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(child.stdin.take().unwrap(), "{body}").unwrap();
        let output = child.wait_with_output().unwrap();
        serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|error| panic!("{error}: {}", String::from_utf8_lossy(&output.stderr)))
    }
}

#[test]
fn managed_run_target_requires_a_pool_stamp_and_matching_binary() {
    let scratch = tempfile::tempdir().unwrap();
    let target = scratch.path().join("run-fixture");
    fs::create_dir(&target).unwrap();
    let executable = target.join("debug/pg-spawnd");
    assert!(!binary::managed_run_target(&target, &executable));
    pg_worker_core::cargo_run_target::touch_run_target(&target);
    assert!(binary::managed_run_target(&target, &executable));
    assert!(!binary::managed_run_target(
        &target,
        &scratch.path().join("debug/pg-spawnd")
    ));
}

#[test]
fn resumes_same_session_and_produces_new_commit() {
    let fixture = Fixture::new();
    let prior = fixture.record();
    let pins = fixture.request();
    let ack = fixture.resume(&pins);
    assert_eq!(ack["ok"], true, "{ack:#}");
    assert_eq!(ack["resume_number"], 1, "{ack:#}");
    let retry = fixture.resume(&pins);
    assert_eq!(retry, ack, "{retry:#}");
    assert_resumed(&fixture, &prior);
}

/// Exercise the owning-host resume with the fixture model's writes under the real sandbox.
#[test]
#[ignore = "requires the enforced Codex workspace-write sandbox on the owning host"]
fn resumes_same_session_inside_admitted_codex_sandbox() {
    let codex = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|dir| dir.join("codex"))
        .find(|path| path.is_file())
        .expect("installed Codex");
    assert_sandbox_resume(&Fixture::new(), &codex);
}

/// Exercise the fixture PATH assertion with a sandbox delegate that prepends a directory.
#[test]
fn resumed_sandbox_fixture_accepts_a_managed_path_prefix() {
    let fixture = Fixture::new();
    let delegate = fixture.root.path().join("bin/fixture-sandbox");
    write_executable(
        &delegate,
        "#!/bin/sh\nset -eu\nwhile [ \"$1\" != -- ]; do shift; done\nshift\nPATH=\"${PWD}/managed-bin:${PATH}\" exec \"$@\"\n",
    );
    assert_sandbox_resume(&fixture, &delegate);
}

/// Wrap the model while preserving the admitted PATH alongside the delegate's PATH.
fn assert_sandbox_resume(fixture: &Fixture, codex: &Path) {
    let launcher = fixture.root.path().join("bin/codex");
    let model = launcher.with_file_name("fixture-model");
    fs::rename(&launcher, &model).unwrap();
    let quote = |path: &Path| format!("'{}'", path.to_str().unwrap().replace('\'', "'\\''"));
    write_executable(
        launcher,
        format!(
            r#"#!/bin/bash
codex={}
model={}
case "$1" in
    sandbox) exec "$codex" "$@" ;;
    exec)
        sandbox_args=()
        for arg in "$@"; do
            case "$arg" in
                sandbox_*) sandbox_args+=(-c "$arg") ;;
            esac
        done
        exec "$codex" sandbox -c approval_policy=never "${{sandbox_args[@]}}" -- /usr/bin/env "PG_FIXTURE_ADMITTED_PATH=$PATH" "$model" "$@"
        ;;
    *) exec "$model" "$@" ;;
esac
"#,
            quote(codex),
            quote(&model),
        ),
    );
    let prior = fixture.record();
    let pins = fixture.request();
    let ack = fixture.resume(&pins);
    assert_eq!(ack["ok"], true, "{ack:#}");
    assert_resumed(fixture, &prior);
}

/// Check that the saved session continued from the worktree's previous head.
fn assert_resumed(fixture: &Fixture, prior: &Value) {
    let end = finished_resume(fixture);
    assert_eq!(
        end["status"],
        "completed",
        "{end:#}\n{}",
        fs::read_to_string(fixture.directory.join("native.log")).unwrap_or_default()
    );
    for key in ["run_id", "host", "session_id", "cwd"] {
        assert_eq!(end[key], prior[key], "{key}");
    }
    assert_eq!(end["resume_from"]["head"], prior["final_head"]);
    assert_eq!(end["resume_from"]["status"], prior["status"]);
    let cwd = Path::new(end["cwd"].as_str().unwrap());
    assert!(cwd.join(".git").is_file(), "expected a linked worktree");
    assert_eq!(git(cwd, &["rev-parse", "HEAD^"]), prior["final_head"]);
    assert_eq!(git(cwd, &["rev-parse", "HEAD"]), end["final_head"]);
    assert_eq!(git(cwd, &["log", "-1", "--format=%s"]), "fix");
}

/// Wait at the fixture boundary for the resumed native writer to settle.
fn finished_resume(fixture: &Fixture) -> Value {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let row = fixture.record();
        if row["ended"].is_number() && row["resume_number"] == 1 {
            return row;
        }
        assert!(Instant::now() < deadline, "{row:#}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn resumes_cancelled_run_through_the_python_control_route() {
    resume_cancelled(true);
}

#[test]
fn resumes_cancelled_run_before_it_records_a_final_head() {
    resume_cancelled(false);
}

/// Exercise coordinator routing and the target's persisted resume pins.
fn resume_cancelled(has_saved_head: bool) {
    let fixture = Fixture::new();
    let mut prior = fixture.record();
    let record_path = fixture.directory.join("record.json");
    prior["status"] = json!("cancelled");
    prior["reason"] = json!("cancelled");
    prior["exit_code"] = json!(1);
    let mut cancelled = prior.clone();
    if !has_saved_head {
        cancelled.as_object_mut().unwrap().remove("final_head");
    }
    cancelled["survivors"] = json!([123]);
    fs::write(&record_path, cancelled.to_string()).unwrap();
    let unsafe_resume = fixture.resume(&fixture.request());
    assert_eq!(unsafe_resume["ok"], false, "{unsafe_resume:#}");
    assert_eq!(fixture.record(), cancelled);
    cancelled.as_object_mut().unwrap().remove("survivors");
    fs::write(&record_path, cancelled.to_string()).unwrap();

    let mut command = test_python::command();
    command.env_clear();
    for (key, value) in fixture.command().get_envs() {
        if let Some(value) = value {
            command.env(key, value);
        }
    }
    let output = command
        .arg("-c")
        .arg(
            r#"
import sys
from plangraph import fleet_snapshot
from plangraph.spawner.remote_ps import resume_run
from plangraph.spawner.service import SpawnService

fleet_snapshot._projection_binary = lambda: sys.argv[1]
result = resume_run(SpawnService(state=sys.argv[2]), sys.argv[3], 'brief marker external fix')
assert result['resume_number'] == 1, result
"#,
        )
        .arg(fixture.spawnd)
        .arg(fixture.root.path().join("state"))
        .arg(RUN)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let retry = fixture.resume(&json!({
        "host": cancelled["host"], "session_id": cancelled["session_id"],
        "cwd": cancelled["cwd"], "final_head": cancelled["final_head"],
        "resume_number": 0, "prompt": "brief marker external fix",
    }));
    assert_eq!(retry["ok"], true, "{retry:#}");
    assert_eq!(retry["resume_number"], 1);
    assert_resumed(&fixture, &prior);
}

#[test]
fn a_cancelled_writer_with_a_missing_worktree_is_refused() {
    let fixture = Fixture::new();
    let mut prior = fixture.record();
    prior["status"] = json!("cancelled");
    let record_path = fixture.directory.join("record.json");
    fs::write(&record_path, prior.to_string()).unwrap();
    let request = fixture.request();
    fs::remove_dir_all(prior["cwd"].as_str().unwrap()).unwrap();

    let refused = fixture.resume(&request);
    assert_eq!(refused["ok"], false, "{refused:#}");
    assert_eq!(refused["error"], "native writer worktree is gone");
    assert_eq!(fixture.record(), prior);
}

#[test]
fn refuses_mismatched_pins_before_start() {
    let fixture = Fixture::new();
    let prior = fixture.record();
    let log = fs::read(fixture.directory.join("native.log")).unwrap();
    for (field, value) in [
        ("host", json!("other-host")),
        ("session_id", json!("other-session")),
        ("cwd", json!("/different/worktree")),
        ("final_head", json!("0".repeat(40))),
        ("resume_number", json!(9)),
        ("host", Value::Null),
        ("session_id", Value::Null),
        ("cwd", Value::Null),
        ("final_head", Value::Null),
    ] {
        let mut request = fixture.request();
        request[field] = value;
        let refused = fixture.resume(&request);
        assert_eq!(refused["ok"], false, "{field}: {refused:#}");
        assert_eq!(fixture.record(), prior, "{field}");
        assert_eq!(fs::read(fixture.directory.join("native.log")).unwrap(), log);
    }
    let cwd = Path::new(prior["cwd"].as_str().unwrap());
    assert_eq!(git(cwd, &["rev-parse", "HEAD"]), prior["final_head"]);
}

/// An owner-local resume from a disk stop still requires batch item status without a saved session.
#[test]
fn resume_disk_stopped_head_starts_a_distinct_run() {
    let fixture = Fixture::new();
    let mut prior = fixture.record();
    prior["status"] = json!("failed");
    prior["reason"] = json!("disk_low");
    prior["exit_code"] = json!(8);
    prior["manifest"]["brief"] =
        json!("---\nname: batch-writer\n---\nfixture batch\nItem key: demo:REFERENCE\n");
    prior.as_object_mut().unwrap().remove("session_id");
    fs::write(fixture.directory.join("record.json"), prior.to_string()).unwrap();
    write_executable(
        fixture.root.path().join("bin/codex"),
        "#!/bin/sh\ncase \"$1\" in\n  sandbox) shift; while [ \"$1\" != '--' ]; do shift; done; shift; exec \"$@\";;\n  --version) echo 'codex-cli 0.169.0'; exit 0;;\nesac\ncat >/dev/null\nif [ ! -f resumed-from.txt ]; then\n  git rev-parse HEAD > resumed-from.txt\n  git add resumed-from.txt\n  git commit -q -m continued -m 'Plan-Item: demo:FIXTURE'\nfi\necho '{\"type\":\"thread.started\",\"thread_id\":\"fixture-session\"}'\necho '{\"type\":\"turn.completed\",\"usage\":{}}'\n",
    );
    let output = fixture
        .command()
        .args(["resume", RUN, "--state"])
        .arg(fixture.root.path().join("state"))
        .output()
        .unwrap();
    let resumed: Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("{error}: {}", String::from_utf8_lossy(&output.stderr)));
    assert_ne!(resumed["run_id"], RUN);
    assert_eq!(resumed["resume_from"]["head"], prior["final_head"]);
    assert_eq!(resumed["manifest"]["brief"], prior["manifest"]["brief"]);
    assert_eq!(resumed["manifest"]["name"], resumed["run_id"]);
    assert_eq!(resumed["lane_admitted"], true);
    assert_eq!(
        resumed["reason"],
        "batch incomplete: missing writer status for demo:FIXTURE"
    );
    assert_eq!(fixture.record(), prior);
    let cwd = Path::new(resumed["cwd"].as_str().unwrap());
    assert_eq!(
        fs::read_to_string(cwd.join("resumed-from.txt"))
            .unwrap()
            .trim(),
        prior["final_head"].as_str().unwrap()
    );
}
