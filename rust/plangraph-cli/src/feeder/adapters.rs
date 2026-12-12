use super::deadline::{
    check_work, deadlines, release_until, request_limit, work_deadline, DEADLINE,
};
use super::{receipts, *};
use pg_worker_core::host_command::capture_until;
use std::fs::{self, OpenOptions};
use std::io::{self, Seek, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn command_error(e: std::io::Error) -> String {
    if e.kind() == std::io::ErrorKind::TimedOut {
        DEADLINE.into()
    } else {
        e.to_string()
    }
}
fn capture_output(cmd: &mut Command, end: Option<Instant>) -> Result<std::process::Output, String> {
    capture_until(cmd, end.map(|end| (end, end)), &mut false, false, Ok).map_err(command_error)
}

/// Bound receipt recovery by both the listing cap and the original launch deadline.
fn listing_deadline(now: Instant) -> Option<Instant> {
    let cap = now + Duration::from_secs(20);
    let end = deadlines().map_or(now + Duration::from_secs(5), |d| d.launch.min(cap));
    (now < end).then_some(end)
}

pub type Env = BTreeMap<String, String>;
/// Run the selected checkout's Python adapter with the configured interpreter.
pub(super) fn python(env: &Env, repo: &Path) -> Command {
    let executable = env
        .get("PLANGRAPH_PYTHON")
        .map(String::as_str)
        .filter(|value| !value.is_empty())
        .unwrap_or("python3");
    let mut cmd = Command::new(executable);
    cmd.current_dir(repo).envs(env);
    // Use the adapter revision from this checkout, not an unrelated editable
    // installation. Preserve additional caller module paths after that source.
    if repo.join("src/plangraph").is_dir() {
        let mut paths = vec![repo.join("src")];
        if let Some(extra) = env.get("PYTHONPATH") {
            paths.extend(std::env::split_paths(extra));
        }
        let path =
            std::env::join_paths(paths).unwrap_or_else(|_| repo.join("src").into_os_string());
        cmd.env("PYTHONPATH", path);
    }
    cmd
}
/// Construct the spawner's read-only run listing command.
pub(super) fn spawner_listing(env: &Env, repo: &Path) -> Command {
    let mut command = python(env, repo);
    command.args(["-m", "plangraph.spawner.cli", "ps"]);
    command
}

pub(super) fn output(mut cmd: Command) -> Result<Value, String> {
    cmd.stdin(Stdio::null()).env("PYTHONDONTWRITEBYTECODE", "1");
    let out = capture_output(&mut cmd, work_deadline())?;
    if !out.status.success() {
        return Err("adapter returned failure".into());
    }
    serde_json::from_slice(&out.stdout).map_err(|_| "adapter returned invalid JSON".into())
}
pub(super) fn quota_snapshots(env: &Env, repo: &Path) -> Result<Value, String> {
    snapshot_rows(env, repo, "id")
}
/// The same read-only source with every stored row, oldest id first, for readers that pick
/// the newest observation themselves.
pub(super) fn quota_snapshot_history(env: &Env, repo: &Path) -> Result<Value, String> {
    snapshot_rows(env, repo, "all")
}
fn snapshot_rows(env: &Env, repo: &Path, latest: &str) -> Result<Value, String> {
    let mut cmd = python(env, repo);
    cmd.args(["-c", "import json, sys; from plangraph.routing_support.quota_snapshots import fetch_snapshot_rows; print(json.dumps(fetch_snapshot_rows(latest=sys.argv[1])))", latest]);
    output(cmd)
}
pub trait Transport {
    fn call(&self, verb: &str, body: Option<Value>) -> Result<Value, String>;
    fn call_before(
        &self,
        verb: &str,
        body: Option<Value>,
        _end: Option<Instant>,
    ) -> Result<Value, String> {
        self.call(verb, body)
    }
}
pub(super) fn release_claim(keeper: &impl Transport, key: &str, epoch: u64) -> Result<(), String> {
    release_before(keeper, key, epoch, work_deadline())
}
fn release_before(
    keeper: &impl Transport,
    key: &str,
    epoch: u64,
    end: Option<Instant>,
) -> Result<(), String> {
    keeper
        .call_before(
            "release?fmt=json",
            Some(json!({"key":key,"epoch":epoch})),
            end,
        )
        .map(|_| ())
}
pub(super) struct Keeper<'a> {
    pub env: &'a Env,
}
/// The same keeper transport with a caller-chosen request limit, for verbs that read git.
pub struct SlowKeeper<'a> {
    pub env: &'a Env,
    pub max_time_secs: u32,
}
pub(crate) const KEEPER_TIMEOUT: &str = "keeper request timed out";
mod http;
use http::http_response;
pub use http::MERGE_INDEX_EXPIRED;
impl Transport for Keeper<'_> {
    fn call(&self, verb: &str, body: Option<Value>) -> Result<Value, String> {
        self.call_before(verb, body, work_deadline())
    }
    fn call_before(
        &self,
        verb: &str,
        body: Option<Value>,
        end: Option<Instant>,
    ) -> Result<Value, String> {
        post(self.env, verb, body, 20, end)
    }
}
impl Transport for SlowKeeper<'_> {
    fn call(&self, verb: &str, body: Option<Value>) -> Result<Value, String> {
        post(self.env, verb, body, self.max_time_secs, None)
    }
}
fn post(
    env: &Env,
    verb: &str,
    body: Option<Value>,
    max_time_secs: u32,
    end: Option<Instant>,
) -> Result<Value, String> {
    let now = Instant::now();
    let max_time_secs = match end {
        Some(end) => request_limit(end, now, max_time_secs).ok_or(DEADLINE)?,
        None => max_time_secs,
    };
    let url = env.get("PG_URL").ok_or("PG_URL missing")?;
    let path = env.get("PG_TOKEN_FILE").ok_or("PG_TOKEN_FILE missing")?;
    let token = fs::read_to_string(path).map_err(|_| "keeper token file unreadable")?;
    let token = token.trim();
    if token.is_empty()
        || !token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.=+/".contains(&b))
    {
        return Err("invalid keeper token".into());
    }
    let config = format!("header = \"Authorization: Bearer {token}\"\n");
    let mut input = tempfile::tempfile().map_err(|_| "keeper request failed")?;
    input
        .write_all(config.as_bytes())
        .and_then(|_| input.rewind())
        .map_err(|_| "keeper request failed")?;
    let mut cmd = Command::new("curl");
    cmd.envs(env);
    cmd.args([
        "--disable",
        "--silent",
        "--max-time",
        &max_time_secs.to_string(),
        "--proto",
        "=http,https",
        "--config",
        "-",
        "--write-out",
        "\n%{http_code}\n%{content_type}\n%{size_download}",
    ])
    .arg(format!("{}/v1/{verb}", url.trim_end_matches('/')))
    .stdin(input);
    if let Some(body) = body {
        cmd.args([
            "--header",
            "Content-Type: application/json",
            "--data",
            &body.to_string(),
        ]);
    }
    let out = capture_output(&mut cmd, end)?;
    if !out.status.success() {
        if out.status.code() == Some(28) {
            return Err(KEEPER_TIMEOUT.into());
        }
        return Err("keeper request refused or unreachable".into());
    }
    http_response(&out.stdout, verb)
}

fn pin_local(cmd: &mut Command, dir: &Path) -> io::Result<()> {
    let path = dir.join("placement.json");
    crate::atomic::write(&path, br#"{"hosts":{},"public_repos":[]}"#)
        .map_err(|_| io::Error::other("cannot write local placement policy"))?;
    cmd.env("PLANGRAPH_OVERFLOW_HOSTS", path);
    Ok(())
}

pub(super) struct Adapters<'a, T> {
    pub keeper: T,
    pub env: &'a Env,
    pub repo: PathBuf,
    pub state: PathBuf,
    pub host: String,
}
impl<T: Transport> Launch for Adapters<'_, T> {
    fn time_left(&self) -> bool {
        check_work().is_ok()
    }
    fn claim(&mut self, key: &str) -> Result<u64, ClaimError> {
        let result = self
            .keeper
            .call("claim?fmt=json", Some(json!({"key":key})))
            .map_err(|e| {
                if let Some(code) = e.strip_prefix("item_refused:") {
                    ClaimError::Refused(code.into())
                } else {
                    ClaimError::Unavailable(e)
                }
            })?;
        result["epoch"].as_u64().ok_or_else(|| {
            ClaimError::Unavailable("claim result missing epoch; reconcile claim".into())
        })
    }
    fn release(&mut self, key: &str, epoch: u64) -> Result<(), String> {
        self.release_pending(key, epoch, 1)
    }
    fn release_pending(&mut self, key: &str, epoch: u64, pending: u32) -> Result<(), String> {
        let end = deadlines().map(|d| release_until(d.hard, Instant::now(), pending));
        release_before(&self.keeper, key, epoch, end)
    }
    /// Create the status file with `create_new`, so no two launches (of any feeder host on this
    /// filesystem) ever hold the same file; a taken name gets a numeric suffix.
    fn allocate_status(&mut self, wanted: &str) -> Result<String, String> {
        let path = Path::new(wanted);
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).map_err(|_| "cannot create review directory")?;
        }
        let stem = wanted.strip_suffix(".txt").unwrap_or(wanted);
        for n in 0..64 {
            let candidate = if n == 0 {
                wanted.to_owned()
            } else {
                format!("{stem}-{n}.txt")
            };
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&candidate)
            {
                Ok(_) => return Ok(candidate),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(_) => return Err("cannot create status file".into()),
            }
        }
        Err("no free status file name".into())
    }
    fn rival(
        &mut self,
        key: &str,
        files: &[String],
        batch: &[String],
    ) -> Result<Option<String>, String> {
        if files.is_empty() {
            return Ok(None);
        }
        let snapshot = self.keeper.call("snapshot?fmt=json", None)?;
        let now = chrono::Utc::now();
        let others = snapshot["items"]
            .as_array()
            .ok_or("snapshot missing items")?;
        for other in others {
            let Some(name) = other["key"].as_str() else {
                continue;
            };
            let lapsed = other["lease_until"]
                .as_str()
                .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
                .is_some_and(|at| at < now);
            let project = |k: &str| k.split_once(':').map(|(p, _)| p.to_owned());
            if project(name) != project(key)
                || name == key
                || batch.iter().any(|k| k == name)
                || other["state"] != "claimed"
                || lapsed
            {
                continue;
            }
            // A claim whose scope cannot be read is a rival: unknown files may overlap.
            let overlap = |paths: &[String]| {
                paths
                    .iter()
                    .any(|a| files.iter().any(|b| super::scope::overlaps(a, b)))
            };
            let note_conflict = decode_task(other).map_or(true, |task| overlap(&task.files));
            // A writer launched from a spec holds its entire write set, even if the keeper note predates it.
            let spec_conflict = match super::specs::write_set(&self.repo, name) {
                Ok(Some(paths)) => overlap(&paths),
                Ok(None) => false,
                Err(_) => true,
            };
            if note_conflict || spec_conflict {
                return Ok(Some(name.to_owned()));
            }
        }
        Ok(None)
    }
    fn start(
        &mut self,
        card: &Value,
        brief: &str,
        claims: &BTreeMap<String, u64>,
    ) -> Result<Value, String> {
        self.start_with_ownership(card, brief, claims)
            .map_err(|(error, _)| error)
    }
    fn start_with_ownership(
        &mut self,
        card: &Value,
        brief: &str,
        claims: &BTreeMap<String, u64>,
    ) -> Result<Value, (String, bool)> {
        // The reserved status file is given back only while no writer can have started: when
        // the spawner never ran. Once it ran, a lost or malformed receipt does not prove that
        // no writer started, and a freed name could be reserved again while that writer appends.
        let mut spawner_ran = false;
        let result = self.launch(card, brief, claims, &mut spawner_ran);
        if result.is_err() && !spawner_ran {
            if let Some(path) = card["writer_status_path"].as_str() {
                let _ = fs::remove_file(path);
            }
        }
        result.map_err(|error| {
            let refused = receipts::definitive(&error);
            (command_error(error), spawner_ran && !refused)
        })
    }
}
impl<T: Transport> Adapters<'_, T> {
    /// Adopt only a unique admission linked to the status file reserved for this launch.
    fn listed_admission(&self, card: &Value) -> Option<Value> {
        let status_path = card["writer_status_path"].as_str()?;
        let end = listing_deadline(Instant::now())?;
        let mut command = spawner_listing(self.env, &self.repo);
        let out = capture_output(command.arg("--local").stdin(Stdio::null()), Some(end)).ok()?;
        if !out.status.success() {
            return None;
        }
        let listing: Value = serde_json::from_slice(&out.stdout).ok()?;
        let mut matching = listing["runs"].as_array()?.iter().filter(|run| {
            run["role"] == "implement"
                && run["overflow_remote"] != true
                && run["origin_receipt"] != true
                && (run["writer_status_path"] == status_path
                    || run["card"]["writer_status_path"] == status_path)
                && receipts::admitted(run)
        });
        let run = matching.next()?;
        matching.next().is_none().then(|| run.clone())
    }

    /// Launch within the tick's budget and keep the claim association with its admitted run.
    fn launch(
        &self,
        card: &Value,
        brief: &str,
        claims: &BTreeMap<String, u64>,
        spawner_ran: &mut bool,
    ) -> io::Result<Value> {
        check_work().map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?;
        let dir = tempfile::Builder::new()
            .prefix("launch-")
            .tempdir_in(&self.state)
            .map_err(|_| io::Error::other("cannot create launch directory"))?;
        let card_path = dir.path().join("card.json");
        let prompt_path = dir.path().join("brief.md");
        fs::write(&card_path, card.to_string())
            .map_err(|_| io::Error::other("cannot write card"))?;
        fs::write(&prompt_path, brief).map_err(|_| io::Error::other("cannot write brief"))?;
        let mut cmd = python(self.env, &self.repo);
        pin_local(&mut cmd, dir.path())?;
        cmd.args([
            "-m",
            "plangraph.spawner.cli",
            "spawn",
            "--role",
            "implement",
            "--card",
        ])
        .arg(format!("@{}", card_path.display()))
        .arg("--prompt-file")
        .arg(prompt_path)
        .args(["--wait", "0"]);
        let window = deadlines().map(|d| (d.work, d.launch));
        let receipt = capture_until(cmd.stdin(Stdio::null()), window, spawner_ran, true, |out| {
            receipts::parse_launch(&out.stdout, out.status.code())
        });
        let mut run = match receipt {
            Ok(run) => run,
            Err(error) if *spawner_ran && !receipts::definitive(&error) => {
                self.listed_admission(card).ok_or(error)?
            }
            Err(error) => return Err(error),
        };
        if run["host"].as_str().is_none_or(str::is_empty) {
            run["host"] = json!(self.host);
        }
        if !run["started"].is_number() {
            run["started"] = json!(chrono::Utc::now().timestamp_millis() as f64 / 1000.0);
        }
        run["item_key"] = card["item_key"].clone();
        run["files"] = card["files"].clone();
        if card["item_keys"].is_array() {
            run["item_keys"] = card["item_keys"].clone();
        }
        if receipts::write_admission(&dir.path().join("receipt.json"), &run, claims).is_err() {
            run["feeder_warning"] = json!("receipt persistence failed; claim retained");
        }
        let _ = dir.keep();
        Ok(run)
    }
}

#[cfg(test)]
mod tests {
    use super::super::deadline::Deadlines;
    use super::*;
    use std::cell::RefCell;
    use std::time::Duration;

    /// The lookup never gets more than 20 seconds or the remaining launch time.
    #[test]
    fn listing_uses_at_most_twenty_seconds_of_the_shared_launch_window() {
        let start = Instant::now();
        let launch = start + Duration::from_secs(50);
        let _guard = Deadlines {
            work: launch,
            launch,
            hard: launch + Duration::from_secs(20),
        }
        .install();

        assert_eq!(
            listing_deadline(start),
            Some(start + Duration::from_secs(20))
        );
        assert_eq!(
            listing_deadline(start + Duration::from_secs(40)),
            Some(launch)
        );
        assert_eq!(listing_deadline(launch), None);
    }

    #[test]
    fn each_release_gets_a_share_of_the_remaining_hard_window() {
        let start = Instant::now();
        let hard = start + Duration::from_secs(30);
        assert_eq!(
            release_until(hard, start, 3),
            start + Duration::from_secs(10)
        );
        assert_eq!(
            release_until(hard, start, 1),
            start + Duration::from_secs(20)
        );
        assert_eq!(release_until(hard, hard, 2), hard);
    }

    #[test]
    fn request_limit_rounds_up_and_refuses_after_the_deadline() {
        let now = Instant::now();
        assert_eq!(
            request_limit(now + Duration::from_millis(3200), now, 20),
            Some(4)
        );
        assert_eq!(
            request_limit(now + Duration::from_secs(60), now, 20),
            Some(20)
        );
        let _guard = Deadlines {
            work: now,
            launch: now,
            hard: now,
        }
        .install();
        assert_eq!(
            Keeper { env: &Env::new() }.call("ready", None).unwrap_err(),
            "tick_deadline"
        );
    }

    #[test]
    fn status_files_are_reserved_exclusively() {
        let dir = tempfile::tempdir().unwrap();
        let wanted = dir.path().join("reviews/status-a-1-e1.txt");
        let wanted = wanted.to_str().unwrap();
        let mut a = Adapters {
            keeper: Fake(RefCell::new(vec![])),
            env: &Env::new(),
            repo: dir.path().into(),
            state: dir.path().into(),
            host: "h".into(),
        };
        let first = a.allocate_status(wanted).unwrap();
        let second = a.allocate_status(wanted).unwrap();
        assert_eq!(first, wanted);
        assert_eq!(second, wanted.replace("-e1.txt", "-e1-1.txt"));
        assert!(Path::new(&first).is_file() && Path::new(&second).is_file());
    }
    #[test]
    fn python_adapter_uses_the_selected_checkout_before_installed_sources() {
        let d = tempfile::tempdir().unwrap();
        fs::create_dir_all(d.path().join("src/plangraph")).unwrap();
        let extra = d.path().join("extra");
        let env = Env::from([("PYTHONPATH".into(), extra.to_string_lossy().into())]);
        let cmd = python(&env, d.path());
        let path = cmd
            .get_envs()
            .find(|(k, _)| *k == "PYTHONPATH")
            .unwrap()
            .1
            .unwrap();
        assert_eq!(
            std::env::split_paths(path).collect::<Vec<_>>(),
            vec![d.path().join("src"), extra]
        );
    }
    #[cfg(unix)]
    #[test]
    fn binary_not_found_releases_claims() {
        let dir = tempfile::tempdir().unwrap();
        pg_worker_core::executable_test_support::write_private_executable(
            dir.path().join("python3"),
            "#!/bin/sh\nexit 1\n",
        );
        let env = Env::from([
            ("PATH".into(), dir.path().to_string_lossy().into()),
            (
                "PLANGRAPH_PYTHON".into(),
                dir.path()
                    .join("missing-interpreter")
                    .to_string_lossy()
                    .into(),
            ),
        ]);
        let mut adapter = Adapters {
            keeper: Fake(RefCell::new(vec![])),
            env: &env,
            repo: dir.path().into(),
            state: dir.path().into(),
            host: "fixture".into(),
        };
        let error = spawn(
            &json!({"item_key":"plangraph:ITEM"}),
            "fixture",
            &mut adapter,
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.starts_with("spawn failed; claim released:"),
            "{error}"
        );
        assert_eq!(
            adapter.keeper.0.borrow().last().unwrap(),
            &(
                "release?fmt=json".into(),
                Some(json!({"key":"plangraph:ITEM","epoch":19}))
            )
        );
    }
    #[test]
    fn feeder_placement_cannot_overflow_after_local_admission() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let d = tempfile::tempdir().unwrap();
        let parent = d.path().join("parent.json");
        fs::write(&parent, r#"{"hosts":{"remote":{}}}"#).unwrap();
        let env = Env::from([(
            "PLANGRAPH_OVERFLOW_HOSTS".into(),
            parent.to_string_lossy().into(),
        )]);
        let script = r#"import json,os
from pathlib import Path
from plangraph.spawner.overflow import decide
c=json.loads(Path(os.environ['PLANGRAPH_OVERFLOW_HOSTS']).read_text())
rows={n:dict(ssh='fake',ok=True,fresh=True,live_runs=0,mem_available_mb=10000,role_mb=2000,floor_mb=3000) for n in c['hosts']}
print(json.dumps(dict(host=decide(100,2000,3000,rows,True).host)))
"#;
        let mut control = python(&env, root);
        control.args(["-c", script]);
        assert_eq!(output(control).unwrap()["host"], "remote");
        let mut local = python(&env, root);
        pin_local(&mut local, d.path()).unwrap();
        local.args(["-c", script]);
        assert!(output(local).unwrap()["host"].is_null());
    }
    #[test]
    fn keeper_response_distinguishes_merge_index_conflicts() {
        for (code, expected) in [
            ("merge_index_expired", MERGE_INDEX_EXPIRED),
            ("merge_index_running", super::http::MERGE_INDEX_RUNNING),
            ("conflict", "item_refused:conflict"),
        ] {
            let raw = format!("{}\n409", json!({"error":code,"msg":"reworded diagnostic"}));
            assert_eq!(
                http_response(raw.as_bytes(), "claim?fmt=json").unwrap_err(),
                expected
            );
        }
    }
    #[test]
    fn keeper_response_distinguishes_item_refusal_and_infrastructure() {
        assert_eq!(
            http_response(b"{\"epoch\":7}\n200", "claim?fmt=json").unwrap()["epoch"],
            7
        );
        assert_eq!(
            http_response(
                b"{\"error\":\"bad_state\",\"msg\":\"private\"}\n409",
                "claim?fmt=json",
            )
            .unwrap_err(),
            "item_refused:bad_state"
        );
        assert!(
            !http_response(b"{\"error\":\"forbidden\"}\n403", "claim?fmt=json")
                .unwrap_err()
                .starts_with("item_refused:")
        );
        assert!(
            !http_response(b"{\"error\":\"bad_state\"}\n500", "claim?fmt=json")
                .unwrap_err()
                .starts_with("item_refused:")
        );
    }
    struct Fake(RefCell<Vec<(String, Option<Value>)>>);
    impl Transport for Fake {
        fn call(&self, v: &str, b: Option<Value>) -> Result<Value, String> {
            self.0.borrow_mut().push((v.into(), b));
            Ok(json!({"epoch":19}))
        }
    }
    #[test]
    fn keeper_payloads_match_cli_and_release_claim_epoch() {
        let env = Env::new();
        let temp = tempfile::tempdir().unwrap();
        let mut a = Adapters {
            keeper: Fake(RefCell::new(vec![])),
            env: &env,
            repo: temp.path().into(),
            state: temp.path().into(),
            host: "dell".into(),
        };
        let epoch = a.claim("plangraph:A").unwrap();
        a.release("plangraph:A", epoch).unwrap();
        assert_eq!(
            *a.keeper.0.borrow(),
            vec![
                ("claim?fmt=json".into(), Some(json!({"key":"plangraph:A"}))),
                (
                    "release?fmt=json".into(),
                    Some(json!({"key":"plangraph:A","epoch":19}))
                )
            ]
        );
    }
    struct Snapshot(Value);
    impl Transport for Snapshot {
        fn call(&self, _: &str, _: Option<Value>) -> Result<Value, String> {
            Ok(self.0.clone())
        }
    }
    #[test]
    fn rival_is_a_live_claim_on_an_overlapping_file_outside_the_batch() {
        let env = Env::new();
        let temp = tempfile::tempdir().unwrap();
        let future = (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339();
        let past = (chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339();
        let snapshot = json!({"items":[
            {"key":"plangraph:ME","state":"claimed","lease_until":future,"note":"files: [\"src/a.rs\"]"},
            {"key":"plangraph:MATE","state":"claimed","lease_until":future,"note":"files: [\"src/a.rs\"]"},
            {"key":"plangraph:LAPSED","state":"claimed","lease_until":past,"note":"files: [\"src/a.rs\"]"},
            {"key":"plangraph:OPEN","state":"open","note":"files: [\"src/a.rs\"]"},
            {"key":"plangraph:ELSEWHERE","state":"claimed","lease_until":future,"note":"files: [\"src/z.rs\"]"},
            {"key":"autoos:FOREIGN","state":"claimed","lease_until":future,"note":"files: [\"src/a.rs\"]"},
            {"key":"plangraph:THEIRS","state":"claimed","lease_until":future,"note":"files: [\"src/a.rs\"]"}]});
        let mut a = Adapters {
            keeper: Snapshot(snapshot),
            env: &env,
            repo: temp.path().into(),
            state: temp.path().into(),
            host: "dell".into(),
        };
        let files = vec!["src/a.rs".to_owned()];
        let batch = vec!["plangraph:ME".to_owned(), "plangraph:MATE".to_owned()];
        assert_eq!(
            a.rival("plangraph:ME", &files, &batch).unwrap().as_deref(),
            Some("plangraph:THEIRS")
        );
        assert_eq!(a.rival("plangraph:ME", &[], &batch).unwrap(), None);
        let batch = vec!["plangraph:ME".to_owned(), "plangraph:THEIRS".to_owned()];
        assert_eq!(
            a.rival("plangraph:ME", &files, &batch).unwrap().as_deref(),
            Some("plangraph:MATE")
        );
    }
    #[test]
    fn rival_keeps_the_files_assigned_by_its_spec_even_if_its_note_names_older_files() {
        let env = Env::new();
        let temp = tempfile::tempdir().unwrap();
        let specs = temp.path().join("docs/specs");
        std::fs::create_dir_all(&specs).unwrap();
        std::fs::write(
            specs.join("THEIRS.card.yaml"),
            r#"{"cards":{"THEIRS":{"write_set":["src/shared.rs"]}}}"#,
        )
        .unwrap();
        let snapshot =
            json!({"items":[{"key":"plangraph:THEIRS","state":"claimed","files":["src/old.rs"]}]});
        let mut a = Adapters {
            keeper: Snapshot(snapshot),
            env: &env,
            repo: temp.path().into(),
            state: temp.path().into(),
            host: "test".into(),
        };
        assert_eq!(
            a.rival("plangraph:MINE", &["src/shared.rs".into()], &[])
                .unwrap()
                .as_deref(),
            Some("plangraph:THEIRS")
        );
    }
    #[test]
    fn rival_reserves_a_file_aliased_in_either_spec_or_keeper_note() {
        let env = Env::new();
        let repo = tempfile::tempdir().unwrap();
        let specs = repo.path().join("docs/specs");
        std::fs::create_dir_all(&specs).unwrap();
        std::fs::write(
            specs.join("SPEC.card.yaml"),
            r#"{"cards":{"SPEC":{"write_set":["src//./shared.rs"]}}}"#,
        )
        .unwrap();
        for (key, note) in [
            ("plangraph:SPEC", r#"files: ["src/old.rs"]"#),
            ("plangraph:NOTE", r#"files: ["src//./shared.rs"]"#),
            ("plangraph:PARENT", r#"files: ["src/sub/../shared.rs"]"#),
        ] {
            let snapshot = json!({"items":[{"key":key,"state":"claimed","note":note}]});
            let mut adapter = Adapters {
                keeper: Snapshot(snapshot),
                env: &env,
                repo: repo.path().into(),
                state: repo.path().into(),
                host: "test".into(),
            };
            assert_eq!(
                adapter
                    .rival("plangraph:MINE", &["src/shared.rs".into()], &[])
                    .unwrap()
                    .as_deref(),
                Some(key)
            );
        }
    }

    #[test]
    fn invalid_or_unreadable_spec_claim_is_a_rival_even_with_a_disjoint_note() {
        let env = Env::new();
        let repo = tempfile::tempdir().unwrap();
        let specs = repo.path().join("docs/specs");
        std::fs::create_dir_all(&specs).unwrap();
        let spec = specs.join("BROKEN.card.yaml");
        let snapshot = json!({"items":[{"key":"plangraph:BROKEN","state":"claimed",
            "note":r#"files: ["src/elsewhere.rs"]"#}]});
        let mut adapter = Adapters {
            keeper: Snapshot(snapshot),
            env: &env,
            repo: repo.path().into(),
            state: repo.path().into(),
            host: "test".into(),
        };
        for invalid in [b"{".as_slice(), b"\xff"] {
            std::fs::write(&spec, invalid).unwrap();
            assert_eq!(
                adapter
                    .rival("plangraph:MINE", &["src/shared.rs".into()], &[])
                    .unwrap()
                    .as_deref(),
                Some("plangraph:BROKEN")
            );
        }
    }

    #[test]
    fn a_claim_with_unreadable_files_is_a_rival() {
        let env = Env::new();
        let temp = tempfile::tempdir().unwrap();
        let future = (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339();
        let snapshot = json!({"items":[
            {"key":"plangraph:BROKEN","state":"claimed","lease_until":future,"note":"files: {\"invalid\":true}"}]});
        let mut a = Adapters {
            keeper: Snapshot(snapshot),
            env: &env,
            repo: temp.path().into(),
            state: temp.path().into(),
            host: "dell".into(),
        };
        let files = vec!["src/a.rs".to_owned()];
        assert_eq!(
            a.rival("plangraph:ME", &files, &[]).unwrap().as_deref(),
            Some("plangraph:BROKEN")
        );
    }
}
