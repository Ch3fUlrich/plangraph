use super::*;

#[test]
fn final_head_review_ignores_old_head_and_requires_last_canonical_verdict() {
    let head = "b".repeat(40);
    let paths = vec!["src/lib.rs".to_owned()];
    let old = format!(
        "src/lib.rs fine\nHEAD: {}\nVERDICT: ACCEPT\n",
        "a".repeat(40)
    );
    assert_eq!(review_verdict(&old, &head, &paths)["verdict"], "no_verdict");
    let unknown = "src/lib.rs\nVERDICT: ACCEPT\nVERDICT: UNKNOWN\n";
    assert_eq!(
        review_verdict(unknown, &head, &paths)["verdict"],
        "no_verdict"
    );
    let weak = format!("HEAD: {head}\nVERDICT: ACCEPT\n");
    assert_eq!(
        review_verdict(&weak, &head, &paths)["reason"],
        "weak_verdict"
    );
    let changes = format!("HIGH src/lib.rs:3 - x - ENTRY POINT src/main.rs:1\nHEAD: {head}\nVERDICT: REQUEST_CHANGES\n");
    let verdict = review_verdict(&changes, &head, &paths);
    assert_eq!(verdict["verdict"], "REQUEST_CHANGES");
    assert_eq!(verdict["head"], head.as_str());
    let accept = format!("FILES READ: src/lib.rs:3\nHEAD: {head}\nVERDICT: ACCEPT\n");
    assert_eq!(review_verdict(&accept, &head, &paths)["verdict"], "ACCEPT");
}

#[test]
fn terminal_writer_appends_ledger_with_log_tokens_once() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().join("worktree");
    fs::create_dir(&cwd).unwrap();
    let mut host = Host {
        cargo_slot: Default::default(),
        fixture_build: Default::default(),
        lab: Default::default(),
        repo: cwd.clone(),
        run_id: "run-fixture".into(),
        cwd,
        reviews: dir.path().join("reviews"),
        record_path: dir.path().join("record.json"),
        base_ref: "refs/heads/main".into(),
        merge_other: None,
        tool_path: std::env::var("PATH").unwrap(),
        effort: WRITER_EFFORT.into(),
        state: dir.path().to_path_buf(),
        brief: "brief".into(),
        push_ref: None,
        fast_checks_stand_in: None,
        reviews_started: 0,
        review_override: None,
        review_cli: vec!["false".into()],
        python_src: None,
    };
    output(Command::new("git").arg("init").arg(&host.cwd)).unwrap();
    fs::write(
        dir.path().join("native.log"),
        "tokens used\n1,234\ntokens used: 56\n",
    )
    .unwrap();
    let record = json!({"run_id":"run-fixture", "host":"fixture", "started":0,
        "ended":120, "status":"failed", "exit_code":6, "resumes":1,
        "parent_session":"fixture-orchestrator",
        "item_key":"plangraph:FIXTURE", "run_kind":"native-codex", "role":"implement",
        "requested_model": WRITER_MODEL, "plan":{"effort":{"level":"L2","reason":"size_bucket"}}});
    let mut running = record.clone();
    running.as_object_mut().unwrap().remove("ended");
    host.save(&running).unwrap();
    assert!(!dir.path().join("ledger.jsonl").exists());
    host.save_with_observer(&record, |_, ended| {
        assert!(ended);
        Err("fixture registry unavailable".into())
    })
    .unwrap();
    assert!(dir.path().join("ledger.jsonl").exists());
    let observed: Value = serde_json::from_slice(&fs::read(&host.record_path).unwrap()).unwrap();
    assert_eq!(
        observed["work_copy_observation_error"],
        "fixture registry unavailable"
    );
    host.save(&record).unwrap();
    host.save(&record).unwrap();
    let text = fs::read_to_string(dir.path().join("ledger.jsonl")).unwrap();
    assert_eq!(text.lines().count(), 1);
    let row: Value = serde_json::from_str(text.trim()).unwrap();
    assert_eq!(row["host"], "fixture");
    assert_eq!(row["model"], WRITER_MODEL);
    assert_eq!(row["effort"], WRITER_EFFORT);
    assert_eq!(row["parent_session"], "fixture-orchestrator");
    let args = model_args(&host.effort);
    assert_eq!(args[1], row["model"].as_str().unwrap());
    assert!(args[3].ends_with(row["effort"].as_str().unwrap()));
    assert_eq!(row["tokens"], 1290);
    assert_eq!(row["wall_minutes"], 2.0);
    assert_eq!(row["items_given"], 1);
    assert_eq!(row["items_done"], 0);
    assert!(row["changed_lines"].is_null()); // No admitted base on this failure.
    fs::write(dir.path().join("native.log"), "tokens used: 1\n").unwrap();
    assert!(host.save(&record).is_err());
    let saved: Value =
        serde_json::from_str(&fs::read_to_string(&host.record_path).unwrap()).unwrap();
    assert_eq!(saved["ledger_error"], "terminal writer ledger row changed");
    assert_eq!(saved["attempt_capture"], 1);
    let attempt = crate::attempt_outcome::project(saved).unwrap();
    assert_eq!(attempt["requested_model"], WRITER_MODEL);
    assert_eq!(attempt["level"], "L2");
    assert_eq!(
        fs::read_to_string(dir.path().join("ledger.jsonl")).unwrap(),
        text
    );
    let journal = dir.path().join("run-lifecycle");
    fs::write(journal.join("published"), b"1").unwrap();
    fs::write(&host.record_path, serde_json::to_vec(&running).unwrap()).unwrap();
    let page = lifecycle::page(dir.path(), 1).unwrap();
    assert_eq!(page["rows"][0]["status"], "failed");
    let recovered: Value = serde_json::from_slice(&fs::read(&host.record_path).unwrap()).unwrap();
    assert_eq!(recovered["ended"], 120);
}

#[test]
fn ledger_report_sums_runs_per_utc_day_and_marks_unknowns() {
    let dir = tempfile::tempdir().unwrap();
    for (id, ended, tokens) in [
        ("run-a", 120, json!(40)),
        ("run-b", 180, json!(null)),
        ("run-c", 86400, json!(2)),
    ] {
        let path = dir.path().join(id);
        fs::create_dir(&path).unwrap();
        fs::write(
            path.join("ledger.jsonl"),
            format!(
                "{}\n",
                json!({
                    "ended":ended, "tokens":tokens, "wall_minutes":2.0,
                    "items_given":1,"items_done":1,"changed_lines":3,
                    "review_rounds":1,"high_held":0,"med_held":0
                })
            ),
        )
        .unwrap();
    }
    let mut out = Vec::new();
    crate::cli::execute(
        vec!["ledger-report".into(), dir.path().as_os_str().to_owned()],
        &mut out,
        |_| panic!("report must not probe hosts"),
    )
    .unwrap();
    let rows: Vec<Value> = String::from_utf8(out)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["day"], "1970-01-01");
    assert_eq!(rows[0]["runs"], 2);
    assert_eq!(rows[0]["tokens"], 40);
    assert_eq!(rows[0]["tokens_unknown"], 1);
    assert_eq!(rows[0]["changed_lines"], 6);
    assert_eq!(rows[0]["wall_minutes"], 4.0);
    assert_eq!(rows[1]["day"], "1970-01-02");
}

#[test]
fn successful_writer_measures_committed_lines_items_and_json_usage() {
    let dir = tempfile::tempdir().unwrap();
    let mut host = Host {
        cargo_slot: Default::default(),
        fixture_build: Default::default(),
        lab: Default::default(),
        repo: dir.path().into(),
        cwd: dir.path().into(),
        run_id: "run-success".into(),
        reviews: dir.path().join("reviews"),
        record_path: dir.path().join("record.json"),
        base_ref: "refs/heads/main".into(),
        merge_other: None,
        tool_path: std::env::var("PATH").unwrap(),
        effort: WRITER_EFFORT.into(),
        state: dir.path().to_path_buf(),
        brief: "brief".into(),
        push_ref: None,
        fast_checks_stand_in: None,
        reviews_started: 0,
        review_override: None,
        review_cli: vec!["false".into()],
        python_src: None,
    };
    host.git(&["init"]).unwrap();
    let commit = |message: &str| {
        output(
            Command::new("git")
                .arg("-C")
                .arg(dir.path())
                .args(["commit", "-m", message])
                .env("GIT_AUTHOR_NAME", "fixture")
                .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
                .env("GIT_COMMITTER_NAME", "fixture")
                .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid"),
        )
        .unwrap();
    };
    fs::write(dir.path().join("file"), "one\n").unwrap();
    host.git(&["add", "file"]).unwrap();
    commit("base");
    let base = host.head().unwrap();
    fs::write(dir.path().join("file"), "one\ntwo\nthree\n").unwrap();
    host.git(&["add", "file"]).unwrap();
    commit("fixture\n\nPlan-Item: plangraph:FIXTURE");
    let head = host.head().unwrap();
    fs::write(dir.path().join("native.log"), concat!(
        "{\"type\":\"turn.completed\",\"usage\":{\"input_tokens\":120,\"cached_input_tokens\":100,\"output_tokens\":9}}\n",
        "{\"type\":\"turn.completed\",\"usage\":{\"input_tokens\":10,\"output_tokens\":1}}\n"
    )).unwrap();
    let record = json!({"run_id":"run-success","started":60,"ended":240,"exit_code":0,
        "base_sha":base,"final_head":head,"item_key":"plangraph:FIXTURE",
        "review_rounds":1,"review":{"verdict":"ACCEPT"}});
    host.save(&record).unwrap();
    let row: Value =
        serde_json::from_str(&fs::read_to_string(dir.path().join("ledger.jsonl")).unwrap())
            .unwrap();
    assert_eq!(row["changed_lines"], 2);
    assert_eq!(row["items_done"], 1);
    assert_eq!(row["tokens"], 140);
    assert_eq!(row["review_rounds"], 1);
    assert_eq!(row["high_held"], 0);
    assert_eq!(row["med_held"], 0);
    assert_eq!(row["wall_minutes"], 3.0);
}

#[test]
fn stored_accept_without_reviewed_file_is_no_verdict() {
    let dir = tempfile::tempdir().unwrap();
    let prefix = "I am running tests in the background.\n";
    let tail = "\nFINDING none\nVERDICT: ACCEPT\n";
    let text = format!(
        "{prefix}{}{tail}",
        " ".repeat(288 - prefix.len() - tail.len())
    );
    assert_eq!(text.len(), 288);
    let review = review_verdict(&text, "aaaaaaaaaaaaaaaa", &[]);
    let _ = &dir;
    assert_eq!(review["status"], "no_verdict");
    assert_eq!(review["reason"], "weak_verdict");
    assert_ne!(review["verdict"], "ACCEPT");
}

#[test]
fn accept_requires_a_file_read_and_rejects_claimed_toollessness() {
    let paths = ["src/lib.rs".into()];
    for review in [
        "Reviewed only the inline diff for src/lib.rs.\nVERDICT: ACCEPT\n",
        "I had no repository, shell, or test tool available.\nFILES READ: src/lib.rs\nVERDICT: ACCEPT\n",
        "FILES READ: none\nReviewed src/lib.rs.\nVERDICT: ACCEPT\n",
    ] {
        assert_eq!(review_verdict(review, "head", &paths)["verdict"], "no_verdict");
    }
}

#[test]
fn stored_accept_with_changed_path_or_file_line_is_accepted() {
    let dir = tempfile::tempdir().unwrap();
    for citation in ["Reviewed src/lib.rs", "Reviewed Makefile:12"] {
        let text = format!("FILES READ: {citation}\nFINDING none\nVERDICT: ACCEPT\n");
        let _ = &dir;
        assert_eq!(
            review_verdict(
                &text,
                "aaaaaaaaaaaaaaaa",
                &["src/lib.rs".into(), "Makefile".into()]
            )["verdict"],
            "ACCEPT"
        );
    }
}

/// Acceptance needs diff evidence and weak entry-point diagnostics preserve the finding.
#[test]
fn native_verdict_requires_a_changed_path_and_surfaces_the_first_weak_finding() {
    let paths = ["router/bin/fleet-launch".to_owned()];
    let cited = "MED router/bin/fleet-launch:320 - stale role - ENTRY POINT src/entry.rs:9";
    let unrelated = "MED router/bin/unrelated:320 - stale role - ENTRY POINT src/entry.rs:9";
    let verdict = |finding| {
        review_verdict(
            &format!("{finding}\nVERDICT: REQUEST_CHANGES\n"),
            "head",
            &paths,
        )
    };
    assert_eq!(verdict(cited)["verdict"], "REQUEST_CHANGES");
    assert_eq!(verdict(unrelated)["verdict"], "REQUEST_CHANGES");
    let bad_entry = "MED router/bin/unrelated:320 - stale role";
    let weak = verdict(bad_entry);
    assert_eq!(weak["verdict"], "no_verdict");
    assert_eq!(weak["first_finding"], bad_entry);
    let accepted = "FILES READ: router/bin/fleet-launch:320\nVERDICT: ACCEPT";
    assert_eq!(
        review_verdict(accepted, "head", &paths)["verdict"],
        "ACCEPT"
    );
    let outside = "FILES READ: src/entry.rs:9\nVERDICT: ACCEPT";
    assert_eq!(
        review_verdict(outside, "head", &paths)["verdict"],
        "no_verdict"
    );
}

#[test]
fn native_weak_review_exits_as_missing_verdict_without_running_gates() {
    /// The writer commits during its first turn: HEAD is the base until `execute` ran.
    struct Weak(bool);
    impl crate::native_writer::Driver for Weak {
        fn prepare(&mut self) -> Result<String, String> {
            Ok("base".into())
        }
        fn refresh_base(&mut self) -> Result<String, String> {
            panic!("weak review must not relaunch the writer")
        }
        fn supports_capacity_wait(&self) -> bool {
            true
        }
        fn capacity_wait(&mut self, _: u32) -> Result<(), String> {
            panic!("quoted capacity marker must not park a weak verdict")
        }
        fn disk_free(&mut self) -> Result<crate::native_writer::DiskSample, String> {
            Ok(crate::native_writer::DiskSample::fixture(5))
        }
        fn execute(&mut self, session: Option<&str>, _: &str) -> Result<String, String> {
            assert!(session.is_none(), "weak review must not resume the writer");
            self.0 = true;
            Ok("session".into())
        }
        fn head(&mut self) -> Result<String, String> {
            Ok(if self.0 { "head" } else { "base" }.into())
        }
        fn has_commits_beyond(&mut self, base: &str, head: &str) -> Result<bool, String> {
            Ok(base != head)
        }
        fn fast_checks(&mut self, _: &str) -> Result<(), String> {
            panic!("weak review cannot authorize affected checks")
        }
        fn pre_review_gates(&mut self) -> Result<(), String> {
            Ok(())
        }
        fn stamped(&mut self, _: &str) -> bool {
            true
        }
        fn review(&mut self, head: &str, _: Option<&Value>) -> Result<Value, String> {
            Ok(
                json!({"status":"no_verdict", "verdict":"no_verdict", "reason":"weak_verdict",
                    "head":head, "first_finding":"MED unrelated:2 - fixture finding quotes seat_queue_timeout:"}),
            )
        }
        fn gates(&mut self) -> Result<(), String> {
            panic!("weak review cannot authorize final gates")
        }
        fn save(&mut self, _: &Value) -> Result<(), String> {
            Ok(())
        }
    }
    let record = crate::native_writer::run(&mut Weak(false), json!({}), "brief");
    assert_eq!(record["exit_code"], 4);
    let reason = record["reason"].as_str().unwrap();
    assert!(reason.starts_with("weak_verdict"));
    assert!(
        reason.ends_with(
            ": weak_verdict: MED unrelated:2 - fixture finding quotes seat_queue_timeout:"
        ),
        "{reason}"
    );
    assert!(record["review"].is_null());
}

/// Verify the default and the supported explicit efforts at admission.
#[test]
fn batch_fix_unset_writer_effort_is_high() {
    assert_eq!(writer_effort(&json!({})).unwrap(), "high");
    assert_eq!(writer_effort(&json!({"effort":null})).unwrap(), "high");
}

/// Explicit effort decisions can override the default of high.
#[test]
fn writer_effort_defaults_to_high_and_audits_overrides() {
    assert_eq!(writer_effort(&json!({})).unwrap(), "high");
    assert_eq!(
        writer_effort(&json!({"effort":"medium","effort_decision":"D-6397"})).unwrap(),
        "medium"
    );
    assert_eq!(
        writer_effort(&json!({"effort":"xhigh","effort_decision":"D-6397"})).unwrap(),
        "xhigh"
    );
}

#[test]
fn writer_effort_requires_a_decision_to_override_the_default() {
    assert_eq!(WRITER_MODEL, "gpt-6.2-sol");
    assert_eq!(writer_effort(&json!({"effort":"high"})).unwrap(), "high");
    assert_eq!(
        writer_effort(&json!({"effort":"xhigh","effort_decision":"D-6397"})).unwrap(),
        "xhigh"
    );
    let dir = tempfile::tempdir().unwrap();
    let (mut host, _, _) = super::sandbox_tests::fixture_host(&dir);
    for card in [
        json!({"effort":"medium"}),
        json!({"effort":"medium","effort_decision":"because"}),
        json!({"effort":"medium","effort_decision":"D-"}),
    ] {
        assert!(writer_effort(&card)
            .unwrap_err()
            .starts_with("effort_needs_decision"));
    }
    for effort in ["medium", "high", "xhigh", "max"] {
        let card = json!({"effort":effort, "effort_decision":"D-42"});
        check_launch_card(&card).unwrap();
        host.effort = writer_effort(&card).unwrap();
        let command = host
            .writer_command("codex", None, &dir.path().join("run"))
            .unwrap();
        let setting = format!("model_reasoning_effort={effort}");
        assert!(command.get_args().any(|arg| arg == setting.as_str()));
    }
    assert!(writer_effort(&json!({"effort":"low"}))
        .unwrap_err()
        .starts_with("effort_invalid"));
    assert_eq!(model_args("high")[3], "model_reasoning_effort=high");
    assert_eq!(model_args(WRITER_EFFORT)[5], "model_context_window=1000000");
}

#[cfg(unix)]
#[test]
fn host_stamps_fast_checks_and_reads_the_verdict_from_the_review_run_record() {
    let dir = tempfile::tempdir().unwrap();
    let git = |cwd: &Path, args: &[&str]| {
        output(
            Command::new("git")
                .arg("-C")
                .arg(cwd)
                .args(args)
                .env("GIT_AUTHOR_NAME", "fixture")
                .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
                .env("GIT_COMMITTER_NAME", "fixture")
                .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid"),
        )
        .unwrap()
    };
    let remote = dir.path().join("remote.git");
    let cwd = dir.path().join("worktree");
    fs::create_dir_all(&cwd).unwrap();
    git(
        dir.path(),
        &["init", "-q", "--bare", remote.to_str().unwrap()],
    );
    git(&cwd, &["init", "-q", "-b", "main"]);
    git(&cwd, &["remote", "add", "origin", remote.to_str().unwrap()]);
    // The commit-trailer gate records its arguments and fails while gate-red exists.
    fs::create_dir_all(cwd.join("tools")).unwrap();
    fs::write(
        cwd.join("tools/ci_commit_gate.py"),
        "import pathlib, subprocess, sys\nhead = subprocess.check_output(['git', 'rev-parse', sys.argv[sys.argv.index('--head') + 1]], text=True).strip()\npathlib.Path('../gate-runs.txt').open('a').write(' '.join(sys.argv[1:]) + ' ' + head + '\\n')\nsys.exit(1 if pathlib.Path('../gate-red').exists() else 0)\n",
    )
    .unwrap();
    git(&cwd, &["add", "tools"]);
    git(&cwd, &["commit", "-q", "-m", "base"]);
    let base = git(&cwd, &["rev-parse", "HEAD"]);
    git(
        &cwd,
        &["update-ref", "refs/plangraph/native/run-host/base", &base],
    );
    fs::create_dir_all(cwd.join("src")).unwrap();
    fs::write(
        cwd.join("src/lib.rs"),
        "// fixture_symbol is documented here\nfn caller() {\n    fixture_symbol();\n}\n",
    )
    .unwrap();
    git(&cwd, &["add", "src/lib.rs"]);
    git(
        &cwd,
        &[
            "commit",
            "-q",
            "-m",
            "writer\n\nSKIPPED plangraph:OTHER-HOST-ITEM Fixture contract unavailable.\nSKIPPED plangraph:UNLISTED-ITEM Not in this brief.\nSKIPPED plangraph:HOST-TEST-ITEM Waiting for fixture.\n\nPlan-Item: plangraph:HOST-TEST-ITEM\nWriter: gemini-4-hydrogen-high run-6f00f4b3",
        ],
    );
    fs::write(cwd.join("src/more.rs"), "pub fn fixture_symbol() {}\n").unwrap();
    git(&cwd, &["add", "src/more.rs"]);
    git(
        &cwd,
        &[
            "commit",
            "-q",
            "-m",
            "claude\n\nPlan-Item: plangraph:HOST-TEST-ITEM\nWriter: claude-opus-5-5 session_abc",
        ],
    );
    let head = git(&cwd, &["rev-parse", "HEAD"]);
    // The review skill of the checkout (the working-tree copy: this fixture has no origin/main).
    // (Joined from parts: a fixture file, not a repository input of the CI selector.)
    let skill_dir = cwd.join("skills").join("review");
    fs::create_dir_all(&skill_dir).unwrap();
    let skill = include_str!("../../../skills/review/SKILL.md");
    let extended_skill = format!("{skill}\nRun a shell command to check the fixture.\n");
    fs::write(skill_dir.join("SKILL.md"), &extended_skill).unwrap();
    // The writer's checkout carries a planted family table: it must never be imported.
    // (File names are assembled: they are fixtures, not Python inputs of the CI selector.)
    let py = |stem: &str| format!("{stem}.{}", "py");
    let planted = cwd.join("src/plangraph");
    fs::create_dir_all(planted.join("review")).unwrap();
    fs::write(planted.join(py("__init__")), "").unwrap();
    fs::write(planted.join("review").join(py("__init__")), "").unwrap();
    fs::write(
        planted.join("review").join(py("family")),
        "def model_family(model):\n    return 'planted'\n",
    )
    .unwrap();
    let state = dir.path().join("state");
    fs::create_dir_all(state.join("runs/run-host")).unwrap();
    let cli = dir.path().join("review-cli.py");
    fs::write(
        &cli,
        r#"import json, os, pathlib, subprocess, sys
sys.path.insert(0, sys.argv[1])
from plangraph.spawner.prompt_input import compose, resolve_prompt
argv = sys.argv[2:]
value = lambda flag: argv[argv.index(flag) + 1]
state, card = pathlib.Path(value('--state')), json.loads(value('--card'))
assert value('--role') == 'review' and card['repository_review_required']
assert os.environ['PLANGRAPH_HOST_NAME'] == os.environ['PLANGRAPH_HOST'] == 'fixture-origin'
assert 'PLANGRAPH_PLACED_HOST' not in os.environ
verb = argv[argv.index('--state') + 2]
if verb == 'route':
    if (state / 'no-review-seat').exists():
        plan = {'legs': [], 'skipped': [
            {'leg': 'agy-gemini-4-hydrogen-high', 'reason': 'limited'},
            {'leg': 'mimo-v2.6-pro', 'reason': 'repository_review_tools_unavailable'}]}
        if (state / 'review-worker-ready').exists():
            plan['placement'] = {'host': 'fixture-worker', 'overflow_remote': True}
        print(json.dumps(plan))
    else:
        print(json.dumps({'legs': [{'id':'agy-gemini-4-hydrogen-high'}], 'skipped': []}))
    sys.exit(0)
assert verb == 'spawn' and '--cwd' not in argv
families = [argv[i + 1] for i, a in enumerate(argv) if a == '--exclude-family']
# The Writer trailers of base..head (google, anthropic) and the served writer model (openai).
assert sorted(families) == ['anthropic', 'google', 'openai'], families
assert 'cwd' not in card
prompt = resolve_prompt(None, value('--prompt-file'))
assert prompt.startswith('[tools-only]'), prompt
inline = compose(prompt, 'review', 'opencode', None, tool_mode='inline-only')
assert 'Run a shell command to check the fixture.' not in inline, inline
assert 'Item key: plangraph:HOST-TEST-ITEM' in inline, inline
assert 'Done criteria: By test: first line\nsecond criteria line\n' in inline, inline
assert 'Invariants named by the item: never push\n\nWriter brief (item keys and Done-when lines):\nkeep this quoted heading' in inline, inline
head = card['diff_ref']['head']
repo = pathlib.Path(card['diff_ref']['repo'])
assert repo == pathlib.Path.cwd()
assert card['review_workspace'] is True
assert subprocess.check_output(['git', '-C', str(repo), 'rev-parse', head], text=True).strip() == head
assert 'Writer brief' in prompt and 'the item brief' in prompt and head in prompt, prompt
assert 'SKIPPED plangraph:OTHER-HOST-ITEM Fixture contract unavailable.\n' in prompt, prompt
assert 'SKIPPED plangraph:UNLISTED-ITEM' not in prompt, prompt
assert 'SKIPPED plangraph:HOST-TEST-ITEM' not in prompt, prompt
assert 'excluded from this review): anthropic, google, openai.' in prompt, prompt
body = prompt.split('[/review-skill]\n\n', 1)[1]
assert inline.split('\n\n', 1)[1] == body, inline
assert 'git diff ' not in inline and 'Open callers' not in inline and 'CARGO_TARGET_DIR' not in inline, inline
assert body.startswith('Role: independent reviewer') and '=== ITEM CONTEXT' in prompt, prompt
skill, context = prompt.index('Run a shell command to check the fixture.'), prompt.index('=== ITEM CONTEXT')
assert skill < context, prompt
tools = compose(prompt, 'review', 'opencode', None, tool_mode='tools')
assert tools.split('\n\n', 1)[1] == prompt, tools
assert compose(tools, 'review', 'opencode', None, tool_mode='tools') == tools
assert prompt.index('Open callers') < prompt.index('[/tools-only]') < context, prompt
assert 'TEST-GAMING:' in body.split('=== ITEM CONTEXT', 1)[0], prompt
assert 'Item key: plangraph:HOST-TEST-ITEM' in prompt, prompt
assert 'Done criteria: By test: first line\nsecond criteria line\n' in prompt, prompt  # multi-line, whole
assert 'Invariants named by the item: never push\n' in prompt, prompt
assert 'Exact base SHA: ' + card['diff_ref']['base'] + '\n' in prompt, prompt
assert 'Exact head SHA: ' + head + '\n' in prompt, prompt
assert 'Changed public symbols: fixture_symbol\n' in prompt, prompt
assert 'fixture_symbol: src/lib.rs:3\n' in prompt, prompt  # the code use, not the comment or the definition
import re
log = re.search(r'fast checks \(exact head\): ([^;\s]+)', prompt).group(1)
assert log.endswith('/fast-checks/' + head + '.log') and '== ci_commit_gate.py' in pathlib.Path(log).read_text(), prompt
excerpt = re.search(r'with their cargo runs: (\S+\.session\.log)', prompt).group(1)
assert excerpt.endswith('/fast-checks/' + head + '.session.log') and 'cargo test: 3 passed' in pathlib.Path(excerpt).read_text(), prompt
assert '== ci_commit_gate.py (exit status: 0)' in pathlib.Path(log).read_text(), prompt
assert subprocess.check_output(['git', 'rev-parse', 'HEAD'], text=True).strip() == head
run = state / 'runs' / 'run-rv1'
run.mkdir(parents=True, exist_ok=True)
text = 'FILES READ: src/lib.rs:1\nHEAD: ' + head + '\nVERDICT: ACCEPT\n'
(run / 'live.log').write_text(json.dumps({'type': 'result', 'is_error': False, 'result': text}) + '\n')
print('banner line')
print(json.dumps({'run_id': 'run-rv1', 'status': 'completed', 'host': 'fixture-worker', 'head_sha': head, 'live_log': str(run / 'live.log'), 'chosen_leg': {'id': 'agy-gemini-4-hydrogen-high', 'harness': 'agy', 'tool_mode': 'inline-only' if (state / 'inline-seat').exists() else 'tools'}}, indent=2))
"#,
    )
    .unwrap();
    let mut host = Host {
        cargo_slot: Default::default(),
        fixture_build: Default::default(),
        lab: Default::default(),
        repo: cwd.clone(),
        run_id: "run-host".into(),
        cwd: cwd.clone(),
        reviews: dir.path().join("reviews"),
        record_path: state.join("runs/run-host/record.json"),
        base_ref: "refs/heads/main".into(),
        merge_other: None,
        tool_path: std::env::var("PATH").unwrap(),
        effort: WRITER_EFFORT.into(),
        state: state.clone(),
        brief: "the item brief\nPlan item: plangraph:HOST-TEST-ITEM\nTitle: t\n\nInvariants:\nnever push\n\nWriter brief (item keys and Done-when lines):\nkeep this quoted heading\n\nDone criteria:\nBy test: first line\nsecond criteria line\n\nFiles:\nsrc/lib.rs\n\nPlan item: plangraph:OTHER-HOST-ITEM\n"
            .into(),
        push_ref: None,
        fast_checks_stand_in: super::review_tests::stand_in_argv(),
        reviews_started: 0,
        review_override: None,
        review_cli: vec![
            "python3".into(),
            cli.to_string_lossy().into_owned(),
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../src")
                .to_string_lossy()
                .into_owned(),
        ],
        python_src: Some(Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")),
    };
    assert!(!host.stamped(&head));
    // A red commit-trailer gate fails the fast checks without a stamp and blocks the final gates.
    fs::write(dir.path().join("gate-red"), "").unwrap();
    assert!(host
        .fast_checks_with_scrub(&head, None)
        .unwrap_err()
        .to_string()
        .starts_with("ci_commit_gate.py"));
    assert!(!host.stamped(&head));
    assert!(host
        .gates_with_scrub(None)
        .unwrap_err()
        .starts_with("ci_commit_gate.py"));
    fs::remove_file(dir.path().join("gate-red")).unwrap();
    // The writer session log of the turns that produced this head (cargo runs included).
    fs::write(
        state.join("runs/run-host/native.log"),
        "cargo test: 3 passed\n",
    )
    .unwrap();
    host.fast_checks_with_scrub(&head, None).unwrap();
    assert!(host.stamped(&head));
    assert!(!host.stamped(&base));
    super::review_tests::assert_shared_receipt_and_push(&mut host, dir.path(), &head);
    host.gates_with_scrub(None).unwrap();
    let runs = fs::read_to_string(dir.path().join("gate-runs.txt")).unwrap();
    let expected = format!("check --base refs/plangraph/native/run-host/base --head {head} {head}");
    assert_eq!(runs.lines().filter(|l| *l == expected).count(), 4, "{runs}");
    super::review_tests::save_writer_without_artifacts(&mut host);
    let mut writer = crate::records::read_record_file(&host.record_path)
        .unwrap_or_else(|error| panic!("{}", error.into_error_data().message));
    writer["host"] = json!("fixture-origin");
    writer["review_base"] = json!({"head": head, "mode": "current"});
    host.save(&writer).unwrap();
    let review = host.review(&head, None).unwrap();
    assert_eq!(review["verdict"], "ACCEPT", "{review}");
    assert_eq!(review["head"], head.as_str());
    assert_eq!(review["run_id"], "run-rv1");
    assert!(
        super::review_tests::saved_prompt(&host, &head, 1).contains("\nwriter status: missing\n")
    );
    assert_eq!(review["leg"], "agy-gemini-4-hydrogen-high");
    assert_eq!(review["harness"], "agy");
    assert_eq!(review["host"], "fixture-worker");
    assert!(Path::new(review["path"].as_str().unwrap()).is_file());
    assert!(!host
        .reviews
        .join(format!("checkout-{}-1", &head[..8]))
        .exists());
    let unfamiliar_skill =
        extended_skill.replace("name: review", "name: review\nversion: unfamiliar");
    fs::write(skill_dir.join("SKILL.md"), unfamiliar_skill).unwrap();
    super::review_tests::write_writer_artifacts(&host);
    let review = host.review(&head, None).unwrap();
    assert_eq!(review["verdict"], "ACCEPT", "{review}");
    super::review_tests::assert_writer_artifacts(&host, &head);
    // OpenCode legs: no result frame in the live log, the answer is the stdout tail.
    let record = json!({"run_id":"run-rv2", "status":"completed",
        "stdout_tail":format!("HIGH src/lib.rs:1 - x - ENTRY POINT src/main.rs:1\nHEAD: {head}\nVERDICT: REQUEST_CHANGES\n")});
    let text = review_run_text(&state, &record).unwrap();
    assert_eq!(
        review_verdict(
            &text,
            &head,
            &crate::review_citation::diff_paths(&host.cwd, Some(&base), &head),
        )["verdict"],
        "REQUEST_CHANGES"
    );
    fs::write(state.join("inline-seat"), "").unwrap();
    let inline = host.review(&head, None).unwrap();
    assert_eq!(inline["verdict"], "no_verdict", "{inline}");
    assert_eq!(inline["reason"], "repository_review_tools_unavailable");
    assert_eq!(inline["harness"], "agy");
    fs::remove_file(state.join("inline-seat")).unwrap();
    fs::write(state.join("no-review-seat"), "").unwrap();
    let previous = json!({"head":head, "text":"VERDICT: REQUEST_CHANGES"});
    assert!(host
        .review(&head, Some(&previous))
        .unwrap_err()
        .starts_with("NO-NEW-COMMITS:"));
    let previous = json!({"head":base, "text":"VERDICT: REQUEST_CHANGES"});
    let deferred = host.review(&head, Some(&previous)).unwrap();
    assert_eq!(deferred["status"], "deferred_to_batch_seat");
    assert_eq!(deferred["causes"][0]["reason"], "limited");
    assert_eq!(deferred["causes"][1]["leg"], "mimo-v2.6-pro");
    fs::write(state.join("review-worker-ready"), "").unwrap();
    assert_eq!(host.review(&head, None).unwrap()["verdict"], "ACCEPT");
    fs::remove_file(state.join("no-review-seat")).unwrap();
    check_review_resume_after_missing_client(&mut host, &base, &head, &cli);
    check_late_review_reuses_completed_run(&mut host, &head, &cli);
    check_review_replaces_unreadable_run(&mut host, &head, &cli);
    check_review_reads_fallback_seat_results(&mut host, &head, &cli);
    check_review_refuses_an_unexpanded_prompt(&mut host, &head, &cli);
    write_review_transport_fixture(
        &cli,
        "import sys\nprint('wrapper failure', file=sys.stderr)\nsys.exit(10)\n",
    )
    .unwrap();
    let error = host.review(&head, None).unwrap_err();
    assert!(
        error.contains("review CLI failed with exit code 10: wrapper failure"),
        "{error}"
    );
    // A spawner that prints no run record is an error, never a verdict.
    host.review_cli = vec!["true".into()];
    host.review_override = Some(("fixture".into(), "explicit fixture seat".into()));
    assert!(host
        .review(&head, None)
        .unwrap_err()
        .starts_with("review run returned no record"));
    super::review_tests::assert_item_trailers_bound_to_brief(&mut host, |args| git(&cwd, args));
}

#[test]
fn session_excerpt_is_per_head_and_absent_without_a_session_log() {
    let dir = tempfile::tempdir().unwrap();
    let record_dir = dir.path().join("runs/run-x");
    fs::create_dir_all(&record_dir).unwrap();
    let host = Host {
        cargo_slot: Default::default(),
        fixture_build: Default::default(),
        lab: Default::default(),
        repo: dir.path().to_path_buf(),
        run_id: "run-x".into(),
        cwd: dir.path().to_path_buf(),
        reviews: dir.path().join("reviews"),
        record_path: record_dir.join("record.json"),
        base_ref: "refs/heads/main".into(),
        merge_other: None,
        tool_path: std::env::var("PATH").unwrap(),
        effort: WRITER_EFFORT.into(),
        state: dir.path().to_path_buf(),
        brief: "brief".into(),
        push_ref: None,
        fast_checks_stand_in: None,
        reviews_started: 0,
        review_override: None,
        review_cli: vec!["false".into()],
        python_src: None,
    };
    let stamp = dir.path().join("fast-checks").join("h1");
    fs::create_dir_all(stamp.parent().unwrap()).unwrap();
    // No session log: no excerpt, so the brief names none.
    host.session_excerpt(&stamp).unwrap();
    assert!(!stamp.with_extension("session.log").exists());
    // Each stamped head gets only the turns written since the previous one.
    fs::write(record_dir.join("native.log"), "turn one\n").unwrap();
    host.session_excerpt(&stamp).unwrap();
    fs::write(record_dir.join("native.log"), "turn one\nturn two\n").unwrap();
    let second = dir.path().join("fast-checks").join("h2");
    host.session_excerpt(&second).unwrap();
    assert_eq!(
        fs::read_to_string(stamp.with_extension("session.log")).unwrap(),
        "turn one\n"
    );
    assert_eq!(
        fs::read_to_string(second.with_extension("session.log")).unwrap(),
        "turn two\n"
    );
}

#[cfg(unix)]
#[test]
fn session_excerpt_of_a_fixed_head_omits_the_output_of_the_head_whose_gate_failed() {
    const CHILD: &str = "PG_NATIVE_GATE_UMASK_FIXTURE";
    if std::env::var_os(CHILD).is_none() {
        // The mask is process-wide. Set it in a disposable test process so
        // parallel tests retain their own inherited mask.
        let test = std::thread::current();
        let result = output(
            Command::new("sh")
                .args(["-c", "umask 002; exec \"$@\"", "native-gate-umask"])
                .arg(std::env::current_exe().unwrap())
                .args(["--exact", test.name().unwrap(), "--nocapture"])
                .env(CHILD, "1"),
        )
        .unwrap();
        assert!(result.contains("1 passed"), "{result}");
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().join("worktree");
    fs::create_dir_all(cwd.join("tools")).unwrap();
    let git = |args: &[&str]| {
        output(
            Command::new("git")
                .arg("-C")
                .arg(&cwd)
                .args(args)
                .env("GIT_AUTHOR_NAME", "fixture")
                .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
                .env("GIT_COMMITTER_NAME", "fixture")
                .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid"),
        )
        .unwrap()
    };
    git(&["init", "-q", "-b", "main"]);
    fs::write(
        cwd.join("tools/ci_commit_gate.py"),
        "import os, pathlib, sys\nprint('gate umask:', oct(os.umask(0o022)))\nsys.exit(1 if pathlib.Path('../gate-red').exists() else 0)\n",
    )
    .unwrap();
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "one"]);
    let run = dir.path().join("runs/run-x");
    fs::create_dir_all(&run).unwrap();
    let mut host = Host {
        cargo_slot: Default::default(),
        fixture_build: Default::default(),
        lab: Default::default(),
        repo: cwd.clone(),
        run_id: "run-x".into(),
        cwd: cwd.clone(),
        reviews: dir.path().join("reviews"),
        record_path: run.join("record.json"),
        base_ref: "refs/heads/main".into(),
        merge_other: None,
        tool_path: std::env::var("PATH").unwrap(),
        effort: WRITER_EFFORT.into(),
        state: dir.path().to_path_buf(),
        brief: "brief".into(),
        push_ref: None,
        fast_checks_stand_in: super::review_tests::stand_in_argv(),
        reviews_started: 0,
        review_override: None,
        review_cli: vec!["false".into()],
        python_src: None,
    };
    git(&["update-ref", &host.base_pin(), "HEAD"]);
    // Head B: cargo output in the session, then a red gate.
    fs::write(run.join("native.log"), "cargo B failed\n").unwrap();
    fs::write(dir.path().join("gate-red"), "").unwrap();
    git(&["commit", "-q", "--allow-empty", "-m", "B"]);
    let head_b = git(&["rev-parse", "HEAD"]);
    assert!(host.fast_checks(&head_b).is_err());
    // Head C fixes it: only its own turns are its excerpt.
    fs::write(run.join("native.log"), "cargo B failed\ncargo C passed\n").unwrap();
    fs::remove_file(dir.path().join("gate-red")).unwrap();
    git(&["commit", "-q", "--allow-empty", "-m", "C"]);
    let head_c = git(&["rev-parse", "HEAD"]);
    host.fast_checks(&head_c).unwrap();
    let gate_log = host.stamp(&head_c).unwrap().with_extension("log");
    assert!(fs::read_to_string(gate_log)
        .unwrap()
        .contains("gate umask: 0o22\n"));
    let excerpt = host.stamp(&head_c).unwrap().with_extension("session.log");
    assert_eq!(fs::read_to_string(excerpt).unwrap(), "cargo C passed\n");
}

#[cfg(unix)]
#[path = "native_writer_late_review_fixture.rs"]
mod late_fixture;
#[cfg(unix)]
use late_fixture::*;

#[cfg(target_os = "linux")]
#[path = "native_writer_policy_tests.rs"]
mod policy_gate;

#[path = "native_writer_review_entry_point_tests.rs"]
mod entry_point_tests;
