use super::*;

pub(super) struct Fixture {
    pub(super) fx: Fx,
    pub(super) data: tempfile::TempDir,
    pub(super) request: Request,
    pub(super) main: Answer,
}

impl Fixture {
    /// Start a repository with a full-suite policy available on every train head.
    pub(super) fn new() -> Self {
        let fx = Fx::new();
        let policy = fx
            .path()
            .join(pg_worker_core::fast_check_stamp::full::POLICY_PATH);
        std::fs::create_dir_all(policy.parent().unwrap()).unwrap();
        std::fs::write(&policy, r#"{"required_suites":["rust"]}"#).unwrap();
        g(fx.path(), &["add", "configuration"]);
        g(fx.path(), &["commit", "-qm", "Require full Rust checks"]);
        let data = tempfile::tempdir().unwrap();
        let accepts = data.path().join("answers");
        std::fs::create_dir(&accepts).unwrap();
        let main = Answer {
            tip: fx.base(),
            state: State::Green,
            runs: Vec::new(),
            bound_t: 0,
            at: 1,
        };
        let request = Request {
            trains: Vec::new(),
            admission: None,
            out: data.path().into(),
            accept_dir: accepts,
            single_seat: None,
            grant_digest: "fixture".into(),
            snapshot_position: 1,
            attributes: String::new(),
            protected: Vec::new(),
            batches: Default::default(),
        };
        g(
            fx.path(),
            &["update-ref", "refs/remotes/origin/main", &main.tip],
        );
        Self {
            fx,
            data,
            request,
            main,
        }
    }

    /// Build a candidate with counted part receipts and register its fixture CI state.
    pub(super) fn add(&mut self, name: &str, prs: &[u64], ci: Ci) -> Manifest {
        let parts: Vec<_> = prs.iter().map(|pr| {
            let head = self.fx.commit_with_message(
                &self.main.tip,
                &format!("part-{pr}"),
                "part\n",
                &format!("Add part {pr}\n\nPlan-Item: demo:PART-{pr}"),
            );
            std::fs::write(
                self.request.accept_dir.join(format!("answer-{pr}.txt")),
                format!("[served by {} via spawner run run-{pr}, status completed]\nFILES READ: part-{pr}\nHEAD: {head}\nVERDICT: ACCEPT\n", accept::DEFAULT_SINGLE_SEAT),
            ).unwrap();
            part(*pr, &head, None)
        }).collect();
        let base = &self.main.tip;
        let open = BuildOpen {
            build: name.into(),
            base: base.clone(),
            policy_version: git::POLICY_VERSION.into(),
            grant_digest: "fixture".into(),
            snapshot_position: 1,
        };
        let branch = format!("land/train-{name}");
        let b = Build {
            repo: self.fx.path().to_owned(),
            base: base.clone(),
            name: name.into(),
            parts: parts.clone(),
            branch: branch.clone(),
            out: self.data.path().into(),
            accept: accept::AcceptGate::new(
                self.request.accept_dir.clone(),
                accept::DEFAULT_SINGLE_SEAT,
            ),
            attributes: String::new(),
            cap: None,
            resolutions: Vec::new(),
            protected: Vec::new(),
            open: open.clone(),
        };
        cli::build_train(&b, &self.main.state, base).unwrap();
        let path = |ext| {
            self.data
                .path()
                .join(format!("{name}.{ext}.json"))
                .to_string_lossy()
                .into_owned()
        };
        let manifest: Manifest = cli::read(&path("manifest")).unwrap();
        std::fs::write(path("parts"), serde_json::to_vec(&parts).unwrap()).unwrap();
        std::fs::write(
            path("freeze"),
            serde_json::to_vec(&Freeze {
                policy_version: open.policy_version,
                base: base.clone(),
                grant_digest: open.grant_digest,
                selection: parts,
            })
            .unwrap(),
        )
        .unwrap();
        self.request.trains.push(Train {
            branch,
            head: manifest.train_sha.clone(),
            ci,
            manifest: path("manifest"),
            open: path("open"),
            freeze: path("freeze"),
            parts: path("parts"),
            result: path("result"),
            resolution_log: None,
        });
        manifest
    }

    /// Drive a tick using the persisted fixture state.
    pub(super) fn run(&self) -> Value {
        drive(
            self.fx.path(),
            &self.request,
            &self.main,
            &self.data.path().join("hosts.json"),
        )
        .unwrap()
    }

    /// Publish a successful host report through the same verifier the coordinator uses.
    pub(super) fn stamp(&self, head: &str) {
        use pg_worker_core::fast_check_stamp::full;
        let registry = self.data.path().join("hosts.json");
        std::fs::write(
            &registry,
            include_str!("../../../../docs/schemas/examples/hosts.example.json"),
        )
        .unwrap();
        let tree = g(self.fx.path(), &["rev-parse", &format!("{head}^{{tree}}")]);
        let report = json!({
            "kind": "full", "version": 1, "source": "registered_host",
            "head": head, "tree": tree, "host": "code", "run_id": "fixture-run",
            "job_id": "fixture-job", "exit": 0, "finished_at": self.main.at,
            "required_suites": ["rust"], "suites": [{"id":"rust", "cases":1, "exit":0}]
        });
        let bytes = serde_json::to_vec(&report).unwrap();
        let path = self.data.path().join("full-report.json");
        std::fs::write(&path, &bytes).unwrap();
        full::publish(
            self.fx.path(),
            &registry,
            &full::Expected {
                repo_id: "plangraph",
                head,
                host: "code",
                run_id: "fixture-run",
                job_id: "fixture-job",
                sha256: &format!("{:x}", Sha256::digest(&bytes)),
                now: self.main.at,
            },
            &path,
        )
        .unwrap();
    }
}
