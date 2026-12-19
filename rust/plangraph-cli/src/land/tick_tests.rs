use super::*;
use crate::land::build_tests::part;
use std::collections::BTreeSet;

fn incoming(pr: u64, accepted_at: i64) -> Accepted {
    Accepted {
        part: part(pr, &format!("{pr:040x}"), None),
        accepted_at,
    }
}

#[test]
fn tick_closes_at_three_heads_or_one_hour_and_keeps_selection_order() {
    let one = incoming(1, 100);
    let three = [one.clone(), incoming(2, 200), incoming(3, 300)];
    assert!(select(3699, std::slice::from_ref(&one), &[], 4).is_empty());
    assert_eq!(select(3700, std::slice::from_ref(&one), &[], 4), [one.part]);
    assert_eq!(select(300, &three, &[], 4), three.map(|entry| entry.part));
}

#[test]
fn parts_already_in_an_open_train_do_not_trigger_a_second_tick() {
    let accepted = [incoming(1, 100), incoming(2, 200), incoming(3, 300)];
    let covered = accepted.each_ref().map(|entry| entry.part.clone());
    assert!(select(9000, &accepted, &covered, 4).is_empty());
}

#[test]
fn tick_limits_new_heads_to_five_and_defers_the_rest() {
    let accepted: Vec<_> = (1..=6).map(|n| incoming(n, 100)).collect();
    assert_eq!(select(100, &accepted, &[], 5).len(), 5);
    assert_eq!(select(100, &accepted, &[], 2).len(), 2);
}

/// Conflicting scheduled parts report a wait and leave no candidate refs or pending plan.
#[test]
fn tick_waits_when_the_scheduled_selection_cannot_be_built() {
    use crate::land::build_tests::{g, Fx};
    let fixture = Fx::new();
    let dir = tempfile::tempdir().unwrap();
    let base = fixture.base();
    let parts: Vec<_> = [(1, "first\n"), (2, "second\n")]
        .into_iter()
        .map(|(pr, content)| part(pr, &fixture.commit(&base, "shared.txt", content), None))
        .collect();
    let accepts = dir.path().join("answers");
    let accept = crate::land::accept_tests::fixture_gate(&accepts, &parts);
    let config = Config {
        computed_go_request: None,
        mode: Mode::Apply,
        parts: dir.path().join("ready.json"),
        accept_dir: accepts,
        single_seat: None,
        out: dir.path().join("trains"),
        grant_digest: "fixture".into(),
        snapshot_position: 1,
        attributes: String::new(),
        protected: Vec::new(),
    };
    let main = Answer {
        tip: base.clone(),
        state: State::Green,
        runs: Vec::new(),
        bound_t: 0,
        at: 4000,
    };
    let journal = dir.path().join("pending.json");
    let mut forge = FakeForge::default();
    for _ in 0..2 {
        let plan = Plan::new(&base, parts.clone(), Vec::new(), None).unwrap();
        let rows = finish_plan(
            fixture.path(),
            &config,
            &journal,
            &main,
            &mut forge,
            accept.clone(),
            plan,
            &[],
            false,
        )
        .unwrap();
        assert!(rows[0].contains("conflicting_batches"));
        assert!(!journal.exists());
        assert!(g(
            fixture.path(),
            &["for-each-ref", "refs/heads/land", "refs/land/hold"]
        )
        .is_empty());
    }
    assert!(forge.runs.is_empty());
}

/// A native head remains subject to writer checks even when every writer receipt is unusable.
#[test]
fn tick_does_not_treat_a_native_head_with_unusable_checks_as_a_legacy_part() {
    use crate::land::build_tests::Fx;
    use serde_json::json;

    let fx = Fx::new();
    let dir = tempfile::tempdir().unwrap();
    let main = Answer {
        tip: fx.base(),
        state: State::Green,
        runs: Vec::new(),
        bound_t: 0,
        at: 4000,
    };
    let config = Config {
        computed_go_request: None,
        mode: Mode::Shadow,
        parts: dir.path().join("ready.json"),
        accept_dir: dir.path().join("answers"),
        single_seat: None,
        out: dir.path().join("trains"),
        grant_digest: "fixture".into(),
        snapshot_position: 1,
        attributes: String::new(),
        protected: Vec::new(),
    };
    let head = fx.commit(&main.tip, "part", "native writer\n");
    let entry = Accepted {
        part: part(1, &head, None),
        accepted_at: 100,
    };
    std::fs::write(&config.parts, serde_json::to_vec(&[entry]).unwrap()).unwrap();
    std::fs::create_dir(&config.accept_dir).unwrap();
    std::fs::write(
        config.accept_dir.join("answer-1.txt"),
        format!("[served by {} via spawner run run-1, status completed]\nFILES READ: part\nHEAD: {head}\nVERDICT: ACCEPT\n", accept::DEFAULT_SINGLE_SEAT),
    ).unwrap();
    let writer = dir.path().join(".local/state/plangraph/runs/run-writer");
    std::fs::create_dir_all(&writer).unwrap();
    let journal = dir.path().join("pending.json");
    let mut record = json!({
        "run_id": "run-writer", "run_kind": "native-codex", "repo": fx.path(),
        "admitted_base_sha": main.tip, "final_head": head, "reviews": [],
    });
    let run = |record: &serde_json::Value| {
        std::fs::write(writer.join("record.json"), record.to_string()).unwrap();
        let batches = crate::land::own_replay::native_batches(dir.path(), fx.path()).unwrap();
        let lines = tick_mode(
            fx.path(),
            &config,
            &journal,
            &main,
            &mut FakeForge::default(),
            &batches,
            false,
        )
        .unwrap();
        serde_json::from_str::<serde_json::Value>(&lines[0]).unwrap()
    };
    assert_eq!(run(&record)["reason"], "closing_threshold");
    for (verdict, checked_head, status) in [
        ("ACCEPT", &main.tip, "passed"),
        ("ACCEPT", &head, "failed"),
        ("REQUEST_CHANGES", &head, "passed"),
    ] {
        record["reviews"] = json!([{
            "head": head, "verdict": verdict,
            "head_acceptance": {"head": head, "seat_runs": ["run-1"]},
        }]);
        record["fast_checks"] = json!({"head": checked_head, "status": status});
        assert_eq!(run(&record)["reason"], "closing_threshold");
    }
    record["reviews"][0]["verdict"] = json!("ACCEPT");
    let selected = run(&record);
    assert_eq!(selected["tick"], "close");
    assert_eq!(
        selected["plan"]["parts"][0]["receipt"]["writer_run_id"],
        "run-writer"
    );
}

#[derive(Default)]
pub(super) struct FakeForge {
    open: Vec<Pull>,
    pub(super) closed: Vec<(u64, u64)>,
    runs: Vec<u64>,
    fail_close: bool,
    joined_failure: Option<String>,
    red: Option<(u64, Recovery, Vec<PartIn>)>,
    replayed: Vec<BTreeSet<String>>,
    fail_replay: bool,
}

impl LandingForge for FakeForge {
    fn recovery_current(&mut self, _: &Pull, _: &Recovery) -> Result<bool, String> {
        Ok(true)
    }
    fn recovery_retired(&mut self, source: &Pull, _: &Recovery) -> Result<bool, String> {
        Ok(self.closed.iter().any(|(pr, _)| *pr == source.number))
    }
    fn red_recovery(
        &mut self,
        _: &Path,
        pull: &Pull,
        _: &Manifest,
        _: &[String],
    ) -> Result<Option<(Recovery, Vec<PartIn>)>, String> {
        Ok(self.red.take().and_then(|(pr, recovery, remaining)| {
            (pr == pull.number).then_some((recovery, remaining))
        }))
    }
    fn require_failed_targets(
        &mut self,
        _: &Path,
        _: &Manifest,
        tests: &BTreeSet<String>,
    ) -> Result<(), String> {
        self.replayed.push(tests.clone());
        if self.fail_replay {
            return Err("named failure persists".into());
        }
        Ok(())
    }
    fn retire_red(
        &mut self,
        source: &Pull,
        replacement: Option<&Pull>,
        _: &Recovery,
    ) -> Result<(), String> {
        self.supersede(source, replacement.expect("independent parts remain"))
    }
    fn require_joined(&mut self, _: &Path, _: &Manifest) -> Result<(), String> {
        self.joined_failure.clone().map_or(Ok(()), Err)
    }
    fn open_trains(&mut self) -> Result<Vec<Pull>, String> {
        Ok(self.open.clone())
    }
    fn require_part(&mut self, _pr: u64, _head: &str) -> Result<(), String> {
        Ok(())
    }
    fn require_main(&mut self, _base: &str) -> Result<(), String> {
        Ok(())
    }
    fn publish(&mut self, repo: &Path, branch: &str, head: &str) -> Result<Pull, String> {
        use crate::land::build_tests::g;
        assert_eq!(g(repo, &["rev-parse", branch]), head);
        if let Some(existing) = self.open.iter().find(|pull| pull.branch == branch) {
            return Ok(existing.clone());
        }
        let pull = Pull {
            number: 100 + (self.open.len() + self.closed.len()) as u64,
            branch: branch.into(),
            head: head.into(),
        };
        self.open.push(pull.clone());
        self.runs.push(pull.number);
        Ok(pull)
    }
    fn supersede(&mut self, source: &Pull, replacement: &Pull) -> Result<(), String> {
        assert!(self.open.contains(replacement));
        if self.fail_close {
            return Err("temporary source close failure".into());
        }
        let pointer = (source.number, replacement.number);
        if !self.closed.contains(&pointer) {
            assert!(self.open.contains(source));
            self.open.retain(|pull| pull != source);
            self.closed.push(pointer);
        }
        Ok(())
    }
}

/// Publish the waiting parts while excluding a READY entry whose head is already on main.
#[test]
fn tick_builds_three_parts_folds_one_aged_part_and_resumes_publication() {
    use crate::land::build_tests::Fx;
    let fx = Fx::new();
    let dir = tempfile::tempdir().unwrap();
    let mut main = Answer {
        tip: fx.base(),
        state: State::Red {
            blocking: Vec::new(),
        },
        runs: Vec::new(),
        bound_t: 0,
        at: 1000,
    };
    let config = Config {
        computed_go_request: None,
        mode: Mode::Apply,
        parts: dir.path().join("ready.json"),
        accept_dir: dir.path().join("answers"),
        single_seat: None,
        out: dir.path().join("trains"),
        grant_digest: "fixture".into(),
        snapshot_position: 1,
        attributes: String::new(),
        protected: Vec::new(),
    };
    let journal = dir.path().join("pending.json");
    let mut forge = FakeForge::default();
    let run =
        |main: &Answer, forge: &mut FakeForge| tick(fx.path(), &config, &journal, main, forge);
    let mut landed = part(90, &main.tip, None);
    landed.own_base = Some(main.tip.clone());
    let landed = Accepted {
        part: landed,
        accepted_at: 900,
    };
    let set_ready = |entries: &[Accepted]| {
        let all = entries.iter().chain([&landed]).collect::<Vec<_>>();
        std::fs::write(&config.parts, serde_json::to_vec(&all).unwrap()).unwrap();
    };
    std::fs::create_dir(&config.accept_dir).unwrap();
    let entries: Vec<_> = (1..=4).map(|pr| {
        let head = fx.commit(&main.tip, &format!("part-{pr}"), "part\n");
        std::fs::write(
            config.accept_dir.join(format!("answer-{pr}.txt")),
            format!("[served by {} via spawner run run-{pr}, status completed]\nFILES READ: part-{pr}\nHEAD: {head}\nVERDICT: ACCEPT\n", accept::DEFAULT_SINGLE_SEAT),
        ).unwrap();
        Accepted { part: part(pr, &head, None), accepted_at: 1000 }
    }).collect();
    set_ready(&entries[..3]);

    assert!(run(&main, &mut forge).unwrap()[0].contains("red"));
    assert!(forge.open.is_empty());
    assert!(!config.out.exists());

    main.state = State::Green;
    run(&main, &mut forge).unwrap();
    assert_eq!(forge.runs, [100]);
    run(&main, &mut forge).unwrap();
    assert_eq!(forge.runs, [100]);

    set_ready(&entries);
    main.at = 4599;
    run(&main, &mut forge).unwrap();
    assert_eq!(forge.runs, [100]);

    main.at = 4600;
    forge.fail_close = true;
    assert_eq!(
        run(&main, &mut forge),
        Err("temporary source close failure".into())
    );
    assert!(forge.closed.is_empty());
    assert_eq!(forge.runs, [100, 101]);
    assert!(journal.is_file());
    forge.fail_close = false;
    run(&main, &mut forge).unwrap();
    assert_eq!(forge.runs, [100, 101]);
    assert!(!journal.exists());
    let open = manifests(&config.out, &forge.open).unwrap();
    let mut part_numbers: Vec<_> = open[0].parts.iter().map(|part| part.pr).collect();
    part_numbers.sort_unstable();
    assert_eq!(part_numbers, [1, 2, 3, 4]);

    run(&main, &mut forge).unwrap();
    assert_eq!(forge.runs, [100, 101]);
    assert_eq!(forge.closed, [(100, 101)]);

    let source = forge.open[0].clone();
    let tests = BTreeSet::from(["tests/test_case.py::test_fails".to_owned()]);
    let removed = &entries[1].part;
    forge.red = Some((
        source.number,
        Recovery {
            run: 72,
            attempt: 1,
            tests: tests.clone(),
            dropped: vec![crate::land::train_pace::ParkedPart {
                pr: removed.pr,
                head: removed.head.clone(),
                train: source.head,
                writer_run: None,
                part_receipt: removed.receipt.clone(),
                tests: tests.clone(),
                log: "Tests run 72 attempt 1".into(),
                items: BTreeSet::from(["fixture:BROKEN".into()]),
            }],
        },
        [0, 2, 3]
            .into_iter()
            .map(|i| entries[i].part.clone())
            .collect(),
    ));
    forge.fail_replay = true;
    assert_eq!(
        run(&main, &mut forge).unwrap_err(),
        "named failure persists"
    );
    assert_eq!(forge.runs, [100, 101]);
    assert_eq!(forge.replayed, std::slice::from_ref(&tests));
    forge.fail_replay = false;
    forge.fail_close = true;
    assert_eq!(
        run(&main, &mut forge).unwrap_err(),
        "temporary source close failure"
    );
    assert_eq!(forge.runs, [100, 101, 102]);
    forge.fail_close = false;
    let report = run(&main, &mut forge).unwrap();
    assert!(report[0].contains("fixture:BROKEN"));
    assert_eq!(forge.runs, [100, 101, 102]);
    let pace =
        crate::land::train_pace::Pace::read(&journal.with_file_name("train-pace.json")).unwrap();
    assert!(pace.part_is_parked(&removed.head));
    assert_eq!(pace.cap(), 2);
    assert!(!journal.exists());
}

#[test]
fn tick_cuts_the_counted_writer_ranges_and_reuses_the_published_candidate() {
    use crate::land::build_tests::Fx;
    let fx = Fx::new();
    let dir = tempfile::tempdir().unwrap();
    let main = Answer {
        tip: fx.base(),
        state: State::Green,
        runs: Vec::new(),
        bound_t: 0,
        at: 4000,
    };
    let config = Config {
        computed_go_request: None,
        mode: Mode::Apply,
        parts: dir.path().join("ready.json"),
        accept_dir: dir.path().join("answers"),
        single_seat: None,
        out: dir.path().join("trains"),
        grant_digest: "fixture".into(),
        snapshot_position: 1,
        attributes: String::new(),
        protected: Vec::new(),
    };
    std::fs::create_dir(&config.accept_dir).unwrap();
    let a = fx.commit(&main.tip, "shared", "unaccepted\n");
    let entries = [
        Accepted { part: part(1, &a, None), accepted_at: 90 },
        Accepted { part: part(2, &fx.commit(&a, "shared", "dependent\n"), Some((1, &a))), accepted_at: 100 },
        Accepted { part: part(3, &fx.commit(&a, "b", "independent\n"), Some((1, &a))), accepted_at: 110 },
        Accepted { part: part(4, &fx.commit(&a, "c", "independent\n"), Some((1, &a))), accepted_at: 120 },
        Accepted { part: part(5, &fx.commit(&a, "d", "without writer receipt\n"), Some((1, &a))), accepted_at: 130 },
    ].map(|mut row| {
        if row.part.pr > 1 {
            row.part.own_base = Some(a.clone());
            std::fs::write(
                config.accept_dir.join(format!("{}.txt", row.part.pr)),
                format!("[served by {} via spawner run {}, status completed]\nFILES READ: fixture\nHEAD: {}\nVERDICT: ACCEPT\n",
                        accept::DEFAULT_SINGLE_SEAT, row.part.receipt.run_id, row.part.head),
            ).unwrap();
        }
        if (2..=4).contains(&row.part.pr) {
            let id = format!("run-writer{}", row.part.pr);
            let writer = dir.path().join(".local/state/plangraph/runs").join(&id);
            std::fs::create_dir_all(&writer).unwrap();
            let record = serde_json::json!({
                "run_id": id, "run_kind": "native-codex", "repo": fx.path(),
                "admitted_base_sha": a,
                "reviews": [{"head": row.part.head, "verdict": "ACCEPT",
                    "head_acceptance": {"head": row.part.head,
                        "seat_runs": [row.part.receipt.run_id]}}],
                "fast_checks": {"head": row.part.head, "status": "passed"},
            });
            std::fs::write(writer.join("record.json"), record.to_string()).unwrap();
        }
        row
    });
    std::fs::write(&config.parts, serde_json::to_vec(&entries).unwrap()).unwrap();
    let journal = dir.path().join("pending.json");
    let mut forge = FakeForge {
        joined_failure: Some("joined pre-CI check failed: part #3: broken hook import".into()),
        ..FakeForge::default()
    };
    let batches = crate::land::own_replay::native_batches(dir.path(), fx.path()).unwrap();
    let run = |forge: &mut FakeForge| {
        tick_mode(fx.path(), &config, &journal, &main, forge, &batches, false)
    };
    let refusal = run(&mut forge).unwrap_err();
    assert_eq!(
        refusal,
        "joined pre-CI check failed: part #3: broken hook import"
    );
    assert!(forge.runs.is_empty());
    assert!(!journal.exists());
    forge.joined_failure = None;
    let first = run(&mut forge).unwrap();
    assert!(first[0].contains(&a));
    let manifest = manifests(&config.out, &forge.open).unwrap().remove(0);
    assert_eq!(
        manifest
            .parts
            .iter()
            .map(|part| part.pr)
            .collect::<Vec<_>>(),
        [3, 4]
    );
    assert_eq!(manifest.left_out[0].pr, 2);
    let manifest_json = serde_json::to_value(&manifest).unwrap();
    assert_eq!(
        manifest_json["parts"][0]["receipt"]["writer_run_id"],
        "run-writer3"
    );
    assert_eq!(
        manifest_json["parts"][1]["receipt"]["writer_run_id"],
        "run-writer4"
    );
    assert!(!git::is_ancestor(fx.path(), &a, &manifest.train_sha).unwrap());
    run(&mut forge).unwrap();
    assert_eq!(forge.runs, [100]);
}

#[test]
fn round_two_unbindable_native_heads_do_not_block_legacy_heads() {
    let normal = incoming(1, 100);
    let mut unbound = incoming(2, 100);
    unbound.part.own_base = Some("fixture-base".into());
    let batches = NativeBatches::default();
    let (native, accepted) = batches.admitted(vec![unbound, normal], false, |row| &mut row.part);
    assert!(!native);
    assert_eq!(
        accepted.iter().map(|row| row.part.pr).collect::<Vec<_>>(),
        [1]
    );
}
