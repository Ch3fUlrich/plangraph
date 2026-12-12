use super::*;

impl Host {
    pub(in crate::native_writer_host) fn prepared_fixture(dir: &Path) -> Self {
        let mut host = local_base_fixture(dir);
        host.prepare().unwrap();
        host
    }
}

struct FastCheckFlow {
    host: Host,
    failed: Option<Value>,
    red_head: String,
    reviews: Vec<String>,
}

impl Driver for FastCheckFlow {
    fn prepare(&mut self) -> Result<String, String> {
        self.host.prepare()
    }
    fn refresh_base(&mut self) -> Result<String, String> {
        panic!("the fixture base does not move")
    }
    fn disk_gb(&mut self) -> Result<u64, String> {
        Ok(20)
    }
    fn execute(&mut self, session: Option<&str>, prompt: &str) -> Result<String, String> {
        let red = self.host.cwd.join("fixture-red");
        if let Some(session) = session {
            assert_eq!(session, "fixture-session");
            assert_eq!(self.reviews, [self.red_head.as_str()]);
            let failed = self.failed.as_ref().unwrap();
            assert_eq!(failed["head"], self.red_head);
            assert!(prompt.contains(&self.red_head));
            for sentinel in crate::native_writer_host::review_tests::RED_LINES {
                assert!(failed["output"].as_str().unwrap().contains(sentinel));
                assert!(prompt.contains(sentinel));
            }
            fs::remove_file(red).unwrap();
            git_in(
                &self.host.cwd,
                &["commit", "--allow-empty", "-qm", "correct red check"],
            );
        } else {
            fs::write(red, "").unwrap();
            git_in(
                &self.host.cwd,
                &["commit", "--allow-empty", "-qm", "red check"],
            );
            self.red_head = self.host.head()?;
        }
        Ok("fixture-session".into())
    }
    fn head(&mut self) -> Result<String, String> {
        self.host.head()
    }
    fn has_commits_beyond(&mut self, base: &str, head: &str) -> Result<bool, String> {
        self.host.has_commits_beyond(base, head)
    }
    fn fast_checks(&mut self, head: &str) -> Result<(), String> {
        self.host
            .fast_checks_with_scrub(head, None)
            .map_err(|e| e.to_string())
    }
    fn stamped(&mut self, head: &str) -> bool {
        self.host.stamped(head)
    }
    fn review(&mut self, head: &str, _: Option<&Value>) -> Result<Value, String> {
        assert!(!self.host.stamped(head));
        self.reviews.push(head.into());
        Ok(json!({"head":head,"verdict":"ACCEPT","text":"fixture review","run_id":"fixture"}))
    }
    fn gates(&mut self) -> Result<(), String> {
        self.host.gates_with_scrub(None)
    }
    fn save(&mut self, record: &Value) -> Result<(), String> {
        if record["fast_checks"]["status"] == "failed" {
            self.failed = Some(record["fast_checks"].clone());
        }
        Ok(())
    }
}

#[test]
fn fast_check_output_reaches_the_same_writer_before_review() {
    let dir = tempfile::tempdir().unwrap();
    let mut driver = FastCheckFlow {
        host: local_base_fixture(dir.path()),
        failed: None,
        red_head: String::new(),
        reviews: Vec::new(),
    };
    let record = json!({"run_id":"run-check-flow","role":"implement"});
    let record = native_writer::run(&mut driver, record, "fixture brief");
    assert_eq!(record["exit_code"], 0, "{record}");
    assert_eq!(
        driver.reviews,
        [
            driver.red_head.as_str(),
            record["final_head"].as_str().unwrap()
        ]
    );
    assert!(!driver.host.stamped(&driver.red_head));
}

struct MovingMain {
    host: Host,
    upstream: PathBuf,
    conflict: bool,
    race: bool,
    absorbed: bool,
    original_head: String,
}

impl MovingMain {
    fn advance_main(&self) {
        if self.absorbed {
            git_in(
                &self.host.cwd,
                &["push", "-q", "origin", "HEAD:refs/heads/main"],
            );
            return;
        }
        let file = if self.conflict {
            "writer.txt"
        } else {
            "train.txt"
        };
        fs::write(self.upstream.join(file), "from main\n").unwrap();
        git_in(&self.upstream, &["add", file]);
        git_in(&self.upstream, &["commit", "-qm", "train"]);
        git_in(&self.upstream, &["push", "-q", "origin", "main"]);
    }
}

impl Driver for MovingMain {
    fn prepare(&mut self) -> Result<String, String> {
        self.host.prepare()
    }
    fn refresh_base(&mut self) -> Result<String, String> {
        panic!("unexpected writer relaunch");
    }
    fn prepare_review(&mut self, head: &str) -> Result<Option<native_writer::ReviewBase>, String> {
        self.host.prepare_review(head)
    }
    fn disk_gb(&mut self) -> Result<u64, String> {
        Ok(20)
    }
    fn execute(&mut self, session: Option<&str>, _: &str) -> Result<String, String> {
        if self.absorbed && session.is_some() {
            return Ok("fixture".into());
        }
        assert!(session.is_none(), "clean advances need no writer turn");
        fs::write(self.host.cwd.join("writer.txt"), "from writer\n").unwrap();
        git_in(&self.host.cwd, &["add", "writer.txt"]);
        git_in(&self.host.cwd, &["commit", "-qm", "writer"]);
        self.original_head = self.host.head()?;
        if !self.race {
            self.advance_main();
        }
        Ok("fixture".into())
    }
    fn head(&mut self) -> Result<String, String> {
        self.host.head()
    }
    fn has_commits_beyond(&mut self, base: &str, head: &str) -> Result<bool, String> {
        self.host.has_commits_beyond(base, head)
    }
    fn fast_checks(&mut self, head: &str) -> Result<(), String> {
        self.host.fast_checks(head)
    }
    fn stamped(&mut self, head: &str) -> bool {
        self.host.stamped(head)
    }
    fn review(&mut self, head: &str, previous: Option<&Value>) -> Result<Value, String> {
        assert!(!self.host.stamped(head));
        if self.race {
            self.race = false;
            self.advance_main();
        }
        self.host.review(head, previous)
    }
    fn gates(&mut self) -> Result<(), String> {
        self.host.gates()
    }
    fn push(&mut self, head: &str) -> Result<Option<String>, String> {
        self.host.push(head)
    }
    fn save(&mut self, record: &Value) -> Result<(), String> {
        self.host.save(record)
    }
}

#[test]
fn native_writer_reviews_and_publishes_when_main_moves() {
    for (conflict, race, lane_base, absorbed) in [
        (false, false, false, false),
        (true, false, false, false),
        (false, true, false, false),
        (false, false, true, false),
        (false, false, false, true),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut host = local_base_fixture(dir.path());
        host.run_id = "run-movingmain".into();
        if lane_base {
            git_in(
                &host.repo,
                &["push", "-q", "origin", "HEAD:refs/heads/phase/local-result"],
            );
        } else {
            host.base_ref = "refs/heads/main".into();
        }
        host.record_path = dir
            .path()
            .join("runs")
            .join(&host.run_id)
            .join("record.json");
        host.review_override = Some(("fixture".into(), "fixture review".into()));
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        host.python_src = Some(root.clone());
        host.review_cli = vec![
            crate::test_python::command()
                .get_program()
                .to_string_lossy()
                .into_owned(),
            "-c".into(),
            r#"
import asyncio, json, os, pathlib, sys, tempfile
from types import SimpleNamespace
sys.path.insert(0, sys.argv[1])
from plangraph.spawner.base_fresh import admit_base
from plangraph.spawner.prompt_input import checkout_review

argv = sys.argv[2:]
value = lambda flag: argv[argv.index(flag) + 1]
card = json.loads(value('--card'))
state = pathlib.Path(value('--state'))
record = dict(run_id='run-fixturereview', role='review', cwd=str(pathlib.Path.cwd()))
service = SimpleNamespace(
    result=lambda run_id: json.loads((state / 'runs' / run_id / 'record.json').read_text()),
    _save=lambda _: None,
)
def admit(launch=False):
    if asyncio.run(admit_base(service, record, card, launch=launch)):
        return
    print(json.dumps(record))
    sys.exit(1)
admit()
with tempfile.TemporaryDirectory() as checkout:
    head = checkout_review(card['diff_ref'], str(pathlib.Path(checkout) / 'tree'))
    record['review_source'] = card['diff_ref']['repo']
    admit(launch=True)
    assert record['checked_base_sha'] == head, record
    binding = service.result(card['native_writer_run'])['review_base']
    assert record['review_base'] == binding, record
    assert os.environ['PLANGRAPH_PLACED_HOST'] == os.environ['PLANGRAPH_HOST_NAME'] == 'fixture'
    assert record['base_sha'] == binding['main'], record
    with (state / 'counted-seats').open('a') as log:
        print(head, file=log)
    record.update(status='completed', host='fixture', head_sha=head,
                  chosen_leg=dict(id='fixture', tool_mode='tools'),
                  stdout_tail=f'FILES READ: writer.txt:1\nHEAD: {head}\nVERDICT: ACCEPT\n')
print(json.dumps(record))
"#
            .into(),
            root.join("src").to_string_lossy().into_owned(),
        ];
        let origin = dir.path().join("origin.git");
        git_in(
            dir.path(),
            &["clone", "-q", origin.to_str().unwrap(), "train"],
        );
        let mut driver = MovingMain {
            host,
            upstream: dir.path().join("train"),
            conflict,
            race,
            absorbed,
            original_head: String::new(),
        };
        let record = json!({"run_id": driver.host.run_id, "run_kind": "native-codex", "role": "implement",
                            "status": "running", "repo": driver.host.repo, "host": "fixture"});
        let record = native_writer::run(&mut driver, record, "fixture brief");
        if absorbed {
            assert_eq!(record["exit_code"], 7, "{record}");
            assert!(record["reason"].as_str().unwrap().starts_with("no_commit:"));
            assert_eq!(record["base_sha"], record["admitted_base_sha"]);
            assert_eq!(record["final_head"], driver.original_head);
            assert!(record["fast_checks"].is_null());
            assert!(!dir.path().join("counted-seats").exists());
            continue;
        }
        assert_eq!(record["exit_code"], 0, "{record}");
        let head = driver.host.head().unwrap();
        let main = git_in(&origin, &["rev-parse", "refs/heads/main"]);
        assert_eq!(record["review_base"]["observed_main"], main);
        assert_eq!(record["final_head"], head);
        assert_eq!(record["fast_checks"]["head"], head);
        assert_eq!(record["review"]["head"], head);
        assert_eq!(record["review_rounds"], 1);
        let acceptance = &record["reviews"][0]["head_acceptance"];
        assert_eq!(acceptance["head"], head);
        assert_eq!(acceptance["seat_runs"], json!(["run-fixturereview"]));
        assert!(acceptance["accepted_at"].is_number());
        assert_eq!(
            fs::read_to_string(dir.path().join("counted-seats"))
                .unwrap()
                .trim(),
            head
        );
        assert_eq!(
            git_in(&origin, &["rev-parse", "refs/heads/phase/local-result"]),
            head
        );
        if conflict {
            assert_eq!(record["review_base"]["mode"], "conflict");
            assert_eq!(
                record["review_base"]["conflict_files"],
                json!(["writer.txt"])
            );
            assert_eq!(record["review_base"]["main"], record["admitted_base_sha"]);
            assert_eq!(head, driver.original_head);
            assert!(git_in(&driver.host.cwd, &["status", "--porcelain"]).is_empty());
        } else {
            assert_eq!(record["review_base"]["mode"], "clean");
            assert_eq!(record["review_base"]["main"], main);
        }
        assert_eq!(head, driver.original_head);
        assert_eq!(record["base_sha"], record["admitted_base_sha"]);
        assert_eq!(record["review_base"]["base"], record["admitted_base_sha"]);
        assert_eq!(
            git_in(&driver.host.cwd, &["rev-parse", &driver.host.base_pin()]),
            record["admitted_base_sha"]
        );
        assert_eq!(record["review_base_retry"].is_object(), race);
    }
}

#[test]
fn review_base_refuses_main_divergence_after_a_clean_advance() {
    let dir = tempfile::tempdir().unwrap();
    let mut host = local_base_fixture(dir.path());
    host.base_ref = "refs/heads/main".into();
    let base = host.prepare().unwrap();
    git_in(&host.cwd, &["commit", "--allow-empty", "-qm", "writer"]);
    let head = host.head().unwrap();
    git_in(&host.repo, &["commit", "--allow-empty", "-qm", "train"]);
    git_in(&host.repo, &["push", "-q", "origin", "HEAD:main"]);
    let first = host.prepare_review_base(&head).unwrap();
    assert_eq!(first.mode, "clean");
    let repeated = host.prepare_review_base(&head).unwrap();
    assert_eq!(repeated.mode, "clean");
    assert_eq!(repeated.main, first.main);

    git_in(&host.repo, &["switch", "--detach", &base]);
    git_in(
        &host.repo,
        &["commit", "--allow-empty", "-qm", "different train"],
    );
    git_in(&host.repo, &["push", "-qf", "origin", "HEAD:main"]);
    let error = host.prepare_review_base(&head).err().unwrap();
    assert!(error.contains("origin/main diverged"), "{error}");
    assert_eq!(host.head().unwrap(), head);
}

#[test]
fn review_base_refuses_multiple_merge_bases() {
    let dir = tempfile::tempdir().unwrap();
    let mut host = local_base_fixture(dir.path());
    host.base_ref = "refs/heads/main".into();
    let base = host.prepare().unwrap();
    let tree = git_in(&host.cwd, &["rev-parse", "HEAD^{tree}"]);
    let commit = |args: &[&str]| {
        let mut command = vec!["commit-tree", &tree];
        command.extend_from_slice(args);
        git_in(&host.cwd, &command)
    };
    let left = commit(&["-p", &base, "-m", "left"]);
    let right = commit(&["-p", &base, "-m", "right"]);
    let head = commit(&["-p", &left, "-p", &right, "-m", "writer"]);
    let main = commit(&["-p", &right, "-p", &left, "-m", "train"]);
    git_in(&host.cwd, &["update-ref", "HEAD", &head]);
    git_in(
        &host.cwd,
        &["push", "-q", "origin", &format!("{main}:main")],
    );

    let error = host.prepare_review_base(&head).err().unwrap();
    assert!(error.contains("ambiguous merge base"), "{error}");
    assert_eq!(host.head().unwrap(), head);
}
