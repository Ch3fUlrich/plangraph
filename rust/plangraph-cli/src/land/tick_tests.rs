use super::*;
use crate::land::build_tests::part;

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

#[derive(Default)]
struct FakeForge {
    open: Vec<Pull>,
    closed: Vec<(u64, u64)>,
    runs: Vec<u64>,
    fail_close: bool,
    joined_failure: Option<String>,
}

impl LandingForge for FakeForge {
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
    let set_ready = |entries: &[Accepted]| {
        std::fs::write(&config.parts, serde_json::to_vec(entries).unwrap()).unwrap();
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
    assert_eq!(
        manifests(&config.out, &forge.open).unwrap()[0].parts.len(),
        4
    );

    run(&main, &mut forge).unwrap();
    assert_eq!(forge.runs, [100, 101]);
    assert_eq!(forge.closed, [(100, 101)]);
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
    ].map(|mut row| {
        if row.part.pr > 1 {
            row.part.own_base = Some(a.clone());
            std::fs::write(
                config.accept_dir.join(format!("{}.txt", row.part.pr)),
                format!("[served by {} via spawner run {}, status completed]\nFILES READ: fixture\nHEAD: {}\nVERDICT: ACCEPT\n",
                        accept::DEFAULT_SINGLE_SEAT, row.part.receipt.run_id, row.part.head),
            ).unwrap();
        }
        row
    });
    std::fs::write(&config.parts, serde_json::to_vec(&entries).unwrap()).unwrap();
    let journal = dir.path().join("pending.json");
    let mut forge = FakeForge {
        joined_failure: Some("joined pre-CI check failed: part #3: broken hook import".into()),
        ..FakeForge::default()
    };
    let refusal = tick(fx.path(), &config, &journal, &main, &mut forge).unwrap_err();
    assert_eq!(
        refusal,
        "joined pre-CI check failed: part #3: broken hook import"
    );
    assert!(forge.runs.is_empty());
    assert!(!journal.exists());
    forge.joined_failure = None;
    let first = tick(fx.path(), &config, &journal, &main, &mut forge).unwrap();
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
    assert!(!git::is_ancestor(fx.path(), &a, &manifest.train_sha).unwrap());
    tick(fx.path(), &config, &journal, &main, &mut forge).unwrap();
    assert_eq!(forge.runs, [100]);
}
