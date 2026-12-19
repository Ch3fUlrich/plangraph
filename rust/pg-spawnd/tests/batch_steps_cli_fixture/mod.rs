use pg_spawnd::{batch_steps_cli, batch_steps_cli::Admitted, step_runner::StepActions};
use pg_worker_core::{batch_steps::*, lockfile, lockfile::LockGuard};
use serde_json::{json, Value};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Write as _},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

pub const BASE: &str = "0000000000000000000000000000000000000000";
pub const ITEMS: [&str; 2] = ["demo:ONE", "demo:TWO"];
const SESSION: &str = "fixture-session";
const ROOT_ENV: &str = "BATCH_STEPS_STUB_ROOT";
const RUN: &str = "runs/run-fixture";
const PAUSED: &str = "fixture paused after saved review: ";

pub struct Fixture(tempfile::TempDir);

impl Fixture {
    pub fn new() -> Self {
        let fixture =
            Self(tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap());
        fs::create_dir(fixture.root().join("repo")).unwrap();
        fs::create_dir_all(fixture.root().join(RUN)).unwrap();
        fs::write(fixture.brief(), "fixture prompt\n").unwrap();
        fs::write(
            fixture.request(),
            json!({"prompt":"fixture prompt\n"}).to_string(),
        )
        .unwrap();
        fixture
    }

    pub fn root(&self) -> &Path {
        self.0.path()
    }

    pub fn brief(&self) -> PathBuf {
        self.root().join("brief.md")
    }
    pub fn request(&self) -> PathBuf {
        self.root().join(RUN).join("native-request.json")
    }
    pub fn steps(&self) -> PathBuf {
        steps(self.root())
    }
    pub fn rows(&self) -> Vec<Value> {
        rows(self.root())
    }

    pub fn lock(&self) -> LockGuard {
        lock(self.root()).unwrap()
    }
    pub fn intent(&self, record: Value) {
        fs::write(intent(self.root()), record.to_string()).unwrap();
    }

    pub fn calls(&self) -> Vec<String> {
        match fs::read_to_string(self.root().join("calls")) {
            Ok(text) => text.lines().map(str::to_owned).collect(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(error) => panic!("{error}"),
        }
    }

    pub fn args(&self) -> Vec<String> {
        let provider = std::env::current_exe().unwrap();
        [
            ("--repo", self.root().join("repo").to_str().unwrap()),
            ("--batch-key", "batch-1"),
            ("--item", ITEMS[0]),
            ("--item", ITEMS[1]),
            ("--base", BASE),
            ("--brief", self.brief().to_str().unwrap()),
            ("--steps", self.steps().to_str().unwrap()),
            ("--request", self.request().to_str().unwrap()),
            ("--ci-class-command", provider.to_str().unwrap()),
            ("--train-join-command", provider.to_str().unwrap()),
        ]
        .into_iter()
        .flat_map(|(flag, value)| [flag.into(), value.into()])
        .collect()
    }

    fn command(&self, mode: &str, args: &[String]) -> Command {
        let plan = json!({"steps": [{
            "argv": [std::env::current_exe().unwrap().to_str().unwrap(),
                "--quiet", "--ignored", "--exact", "offline_batch_steps_stub", "--nocapture"],
            "env": {
                (ROOT_ENV): self.root(),
                // The fixture exercises the runner, not the host hold; a clean HOME lets it
                // enter through the only public dispatcher.
                "HOME": self.root().join("home"),
                "BATCH_STEPS_STUB_MODE": mode,
                "BATCH_STEPS_STUB_ARGS": serde_json::to_string(args).unwrap(),
            },
            "receipt": {"begin": "fixture launch began", "end": "fixture launch ended"},
        }]});
        let path = self.root().join("launch-plan.json");
        fs::write(&path, plan.to_string()).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_pg-spawnd"));
        command
            .env_clear()
            .arg("steps")
            .stdin(File::open(path).unwrap());
        command
    }

    pub fn run(&self, mode: &str) -> Receipt {
        self.run_args(mode, &self.args())
    }
    pub fn run_args(&self, mode: &str, args: &[String]) -> Receipt {
        self.command(mode, args).output().unwrap().into()
    }

    pub fn interrupt(&self, mode: &str) {
        let mut child = self
            .command(mode, &self.args())
            .process_group(0)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let (send, receive) = mpsc::channel();
        let mut stderr = BufReader::new(child.stderr.take().unwrap());
        let reader = thread::spawn(move || {
            let mut line = String::new();
            stderr.read_line(&mut line).unwrap();
            let _ = send.send(line);
        });
        let group = i32::try_from(child.id()).unwrap();
        let ready = receive.recv_timeout(Duration::from_secs(10));
        let agent = ready
            .as_ref()
            .ok()
            .and_then(|line| line.trim_end().strip_prefix(PAUSED)?.parse::<i32>().ok());
        // Leave the launcher running so it can reap the interrupted fixture agent.
        let killed = agent.is_some_and(|pid| {
            pid > 0 && unsafe { libc::getpgid(pid) == group && libc::kill(pid, libc::SIGKILL) == 0 }
        });
        if !killed {
            // A broken barrier must not leave a stopped fixture behind.
            unsafe { libc::kill(-group, libc::SIGKILL) };
        }
        let output = child.wait_with_output().unwrap();
        reader.join().unwrap();
        assert!(killed, "{ready:?}\n{output:?}");
        assert_eq!(output.status.code(), Some(1), "{output:?}");
    }
}

#[derive(Debug)]
pub struct Receipt {
    pub code: Option<i32>,
    pub stdout: String,
    stderr: String,
}

impl From<Output> for Receipt {
    fn from(output: Output) -> Self {
        Self {
            code: output.status.code(),
            stdout: String::from_utf8(output.stdout).unwrap(),
            stderr: String::from_utf8(output.stderr).unwrap(),
        }
    }
}

impl Receipt {
    pub fn json(&self) -> Value {
        // The libtest process adds its own banner before the stub's stdout.
        let mut lines = self.stdout.lines().filter(|line| line.starts_with('{'));
        let value =
            serde_json::from_str(lines.next().unwrap_or_else(|| panic!("{self:?}"))).unwrap();
        assert!(lines.next().is_none(), "{self:?}");
        value
    }

    pub fn receipt(self, code: i32, expected: Value) {
        assert_eq!(self.code, Some(code), "{self:?}");
        assert_eq!(self.json(), expected);
    }

    pub fn refusal(self, reason: &str) {
        assert_eq!(self.code, Some(2), "{self:?}");
        assert!(self.stderr.contains(reason), "{self:?}");
        assert!(
            !self.stdout.lines().any(|line| line.starts_with('{')),
            "{self:?}"
        );
    }
}

fn lock(root: &Path) -> Result<LockGuard, String> {
    lockfile::try_lock(&root.join(RUN).join("writer-supervisor.lock"))
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "fixture supervisor is active".into())
}

fn steps(root: &Path) -> PathBuf {
    root.join(RUN).join("steps.json")
}
fn intent(root: &Path) -> PathBuf {
    root.join(RUN).join("batch-steps-intent.json")
}
fn rows(root: &Path) -> Vec<Value> {
    match fs::read(steps(root)) {
        Ok(bytes) => serde_json::from_slice::<Value>(&bytes).unwrap()["rows"]
            .as_array()
            .unwrap()
            .clone(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(error) => panic!("{error}"),
    }
}

pub fn stub() {
    let root = PathBuf::from(std::env::var_os(ROOT_ENV).expect("fixture root"));
    let args: Vec<String> =
        serde_json::from_str(&std::env::var("BATCH_STEPS_STUB_ARGS").unwrap()).unwrap();
    let mode = std::env::var("BATCH_STEPS_STUB_MODE").unwrap();
    let mut tick = 0;
    let result = batch_steps_cli::dispatch_native(
        &args,
        8,
        |_| {
            Ok((
                Admitted {
                    repo_slug: "demo/repo".into(),
                    origin: "fixture-origin".into(),
                    run_id: "run-fixture".into(),
                    host: "fixture-host".into(),
                    lane: "refs/heads/lane/fixture".into(),
                    worktree: root.join("worktree"),
                    items: ITEMS.map(str::to_owned).into(),
                    base: BASE.into(),
                    journal: false,
                    _owner: lock(&root)?,
                },
                Actions {
                    root: root.clone(),
                    mode: mode.clone(),
                },
            ))
        },
        &mut io::stdout().lock(),
        &mut || {
            tick += 1;
            if mode == "after-review" && rows(&root).len() == 5 {
                eprintln!("{PAUSED}{}", std::process::id());
                unsafe { libc::raise(libc::SIGSTOP) };
                panic!("fixture barrier was released");
            }
            if mode == "fail-intent" && rows(&root).len() == 1 && !intent(&root).exists() {
                fs::create_dir(intent(&root)).unwrap();
            }
            tick
        },
    );
    match result {
        Ok(code) => std::process::exit(code),
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(error.exit_code());
        }
    }
}

struct Actions {
    root: PathBuf,
    mode: String,
}

impl Actions {
    fn step(&self, name: &str) {
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.root.join("calls"))
            .unwrap();
        writeln!(file, "{name}").unwrap();
    }
}

/// Fixture policy refusal carried without a review seat ID.
fn defer_cause() -> ReviewRouteCause {
    ReviewRouteCause::new(
        ReviewRouteKind::Policy,
        ReviewRouteStage::SplitDispatch,
        "required_review_family_unavailable",
    )
}

fn head(number: u32) -> String {
    format!("{number:040x}")
}

impl StepActions for Actions {
    fn claim(&mut self, items: &[String]) -> Result<Claim, String> {
        assert_eq!(items, ITEMS);
        self.step("claim");
        Ok(Claim {
            claim: "fixture-claim".into(),
        })
    }
    fn worktree(&mut self, claim: &str, base: &str) -> Result<Worktree, String> {
        assert_eq!((claim, base), ("fixture-claim", BASE));
        self.step("worktree");
        Ok(Worktree {
            worktree: self.root.join("worktree").to_str().unwrap().into(),
        })
    }
    fn write(&mut self, worktree: &str, brief: &str) -> Result<Write, String> {
        assert_eq!(Path::new(worktree), self.root.join("worktree"));
        assert_eq!(fs::read_to_string(brief).unwrap(), "fixture prompt\n");
        self.step("write");
        if self.mode == "failed" {
            return Err("fixture write failed".into());
        }
        Ok(Write {
            session: SESSION.into(),
            head: head(1),
        })
    }
    fn fast_checks(&mut self, head: &str) -> Result<FastChecks, String> {
        self.step("fast_checks");
        Ok(FastChecks {
            stamp: format!("stamp-{head}"),
        })
    }
    fn review(&mut self, commit: &str, stamp: &str) -> Result<Review, String> {
        assert_eq!(stamp, format!("stamp-{commit}"));
        self.step("review");
        let verdict = if commit == head(1) || self.mode == "reject" {
            Verdict::RequestChanges
        } else {
            Verdict::Accept
        };
        Ok(Review {
            verdict,
            review: format!("review-{commit}"),
        })
    }
    /// Model a native deferral saved immediately before a process interruption.
    fn review_outcome(
        &mut self,
        head: &str,
        stamp: &str,
        index: usize,
        attempt: u32,
    ) -> Result<ReviewOutcome, String> {
        if !matches!(self.mode.as_str(), "defer" | "interrupt-deferred") {
            return self.review(head, stamp).map(ReviewOutcome::Verdict);
        }
        self.step("review");
        fs::write(
            self.root.join("native-deferral"),
            json!({
                "head":head,"stamp":stamp,"step_index":index,"attempt":attempt,
            })
            .to_string(),
        )
        .unwrap();
        if self.mode == "interrupt-deferred" {
            eprintln!("{PAUSED}{}", std::process::id());
            unsafe { libc::raise(libc::SIGSTOP) };
            panic!("fixture barrier was released");
        }
        Ok(ReviewOutcome::deferred(defer_cause()))
    }

    /// Return only the fixture's matching saved native deferral.
    fn recover_review_deferral(
        &mut self,
        _: &BatchSteps,
        head: &str,
        stamp: &str,
        index: usize,
        attempt: u32,
    ) -> Result<Option<ReviewRouteCause>, String> {
        let Ok(saved) = fs::read(self.root.join("native-deferral")) else {
            return Ok(None);
        };
        let saved: Value = serde_json::from_slice(&saved).map_err(|error| error.to_string())?;
        Ok(
            (saved == json!({"head":head,"stamp":stamp,"step_index":index,"attempt":attempt}))
                .then(defer_cause),
        )
    }
    fn fix(&mut self, commit: &str, session: &str, review: &str) -> Result<Fix, String> {
        assert_eq!(session, SESSION);
        assert_eq!(review, format!("review-{commit}"));
        self.step("fix");
        Ok(Fix {
            head: head(u32::from_str_radix(&commit[32..], 16).unwrap() + 1),
        })
    }
    fn push_attempt(
        &mut self,
        head: &str,
        stamp: &str,
        review: &str,
        sink: &mut dyn pg_spawnd::step_runner::StageSink,
    ) -> Result<Result<Push, String>, String> {
        let proof = json!({"head":head, "stamp":stamp, "review":review});
        if let Some(saved) = sink.publication(None)? {
            if saved != proof
                || fs::read_to_string(self.root.join("remote-effect"))
                    .as_deref()
                    .ok()
                    != Some("7")
            {
                return Err("fixture publication is uncertain".into());
            }
            return Ok(Ok(Push { pr: 7 }));
        }
        if self.mode == "after-push" {
            sink.publication(Some(&proof))?;
        }
        self.step("push");
        assert_eq!(stamp, format!("stamp-{head}"));
        assert_eq!(review, format!("review-{head}"));
        if self.mode == "after-push" {
            fs::write(self.root.join("remote-effect"), "7").unwrap();
            eprintln!("{PAUSED}{}", std::process::id());
            unsafe { libc::raise(libc::SIGSTOP) };
            panic!("fixture barrier was released");
        }
        Ok(Ok(Push { pr: 7 }))
    }
    fn ci_class(&mut self, commit: &str, pr: u64) -> Result<CiClass, String> {
        self.step("ci_class");
        assert_eq!((commit, pr), (head(2).as_str(), 7));
        Ok(CiClass {
            classification: Classification::Green,
            run: 9,
            attempt: 1,
        })
    }
    fn train_join(
        &mut self,
        commit: &str,
        pr: u64,
        run: u64,
        attempt: u32,
    ) -> Result<TrainJoin, String> {
        self.step("train_join");
        assert_eq!((commit, pr, run, attempt), (head(2).as_str(), 7, 9, 1));
        Ok(TrainJoin {
            train: "fixture-train".into(),
            manifest: "fixture-manifest".into(),
        })
    }
}
