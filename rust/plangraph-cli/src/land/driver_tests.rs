use super::*;
use crate::land::tick_forge::Pull;

#[test]
fn driver_names_the_exact_tested_head_and_rejects_moved_evidence() {
    let name = "b1";
    let tested = "1".repeat(40);
    let live = "2".repeat(40);
    assert!(check_expected_head(name, &tested, &tested).is_ok());
    assert!(check_expected_head(name, &tested, &live)
        .unwrap_err()
        .contains(name));
}

use crate::land::build_tests::{g, part, Fx};
use crate::land::main_state::State;

struct Fixture {
    fx: Fx,
    data: tempfile::TempDir,
    request: Request,
    main: Answer,
}

impl Fixture {
    fn new() -> Self {
        let fx = Fx::new();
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
            batches: BTreeMap::new(),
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

    fn add(&mut self, name: &str, prs: &[u64], ci: Ci) -> Manifest {
        let parts: Vec<_> = prs.iter().map(|pr| {
            let head = self.fx.commit(&self.main.tip, &format!("part-{pr}"), "part\n");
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

    fn run(&self) -> Value {
        drive(self.fx.path(), &self.request, &self.main).unwrap()
    }
}

#[test]
fn first_green_is_handed_to_landing_and_second_replays_main_with_its_original_receipt() {
    let mut fixture = Fixture::new();
    let first = fixture.add("first", &[1], Ci::Green);
    let second = fixture.add("second", &[2], Ci::Green);
    let handoff = fixture.run();
    assert_eq!(handoff["action"], "land");
    assert_eq!(handoff["head"], first.train_sha);

    fixture.main.tip = first.train_sha;
    g(
        fixture.fx.path(),
        &["update-ref", "refs/remotes/origin/main", &fixture.main.tip],
    );
    let to_test = fixture.run();
    assert_eq!(to_test["action"], "test_remerge");
    let next_head = to_test["head"].as_str().unwrap();
    assert_ne!(next_head, second.train_sha);
    let row = &mut fixture.request.trains[1];
    row.head = next_head.into();
    row.manifest = to_test["manifest"].as_str().unwrap().into();
    row.ci = Ci::Running;
    assert_eq!(fixture.run()["action"], "wait");

    // The runner reports the full run of the new head. The replay proof is recomputed.
    fixture.request.trains[1].ci = Ci::Green;
    let handoff = fixture.run();
    assert_eq!(handoff["action"], "land");
    assert_eq!(handoff["replay"]["main_in"], fixture.main.tip);
    let replay: Replay = serde_json::from_value(handoff["replay"].clone()).unwrap();
    let mut go = crate::land::go_verify_tests::green();
    go.base = second.base.clone();
    go.head = next_head.into();
    go.tree = g(
        fixture.fx.path(),
        &["rev-parse", &format!("{next_head}^{{tree}}")],
    );
    go.observed.main_tip = fixture.main.tip.clone();
    go.observed.pr_base = fixture.main.tip.clone();
    go.observed.pr_head = go.head.clone();
    go.approvals[0].head = go.head.clone();
    go.manifest = replay.manifest.clone();
    go.replay = replay;

    let go_codes = crate::land::go_verify_tests::codes;
    assert!(!go_codes(&go).is_empty());
    go.ci.head = go.head.clone();
    go.ci.tree = go.tree.clone();
    assert_eq!(go_codes(&go), ["delta_unbound"]);
    let delta = go.delta.as_mut().unwrap();
    delta.head = go.head.clone();
    delta.manifest = go.manifest.clone();
    assert!(go_codes(&go).is_empty());

    let manifest: Manifest = cli::read(handoff["manifest"].as_str().unwrap()).unwrap();
    assert_eq!(manifest.parts[0].receipt, second.parts[0].receipt);
}

#[test]
fn red_removes_the_attributed_part_and_builds_only_the_remaining_candidate() {
    let mut fixture = Fixture::new();
    let old = fixture.add(
        "red",
        &[1, 2],
        Ci::Red {
            hints: vec![2],
            log: "failure in part 2".into(),
        },
    );
    let output = fixture.run();
    assert_eq!(output["evicted"][0]["pr"], 2);
    let candidates = output["candidates"].as_array().unwrap();
    assert_eq!(candidates.len(), 1);
    let replacement: Manifest = cli::read(candidates[0]["manifest"].as_str().unwrap()).unwrap();
    assert_eq!(replacement.parts.len(), 1);
    assert_eq!(replacement.parts[0].receipt, old.parts[0].receipt);
    assert_eq!(fixture.run(), output);
}

#[test]
fn three_waiting_trains_emit_one_combined_candidate_on_the_new_main() {
    let mut fixture = Fixture::new();
    let original: Vec<_> = (1..=3)
        .map(|pr| fixture.add(&format!("waiting-{pr}"), &[pr], Ci::Running))
        .collect();
    fixture.main.tip = fixture.fx.commit(&fixture.main.tip, "landed", "new main\n");
    g(
        fixture.fx.path(),
        &["update-ref", "refs/remotes/origin/main", &fixture.main.tip],
    );

    let output = fixture.run();
    assert_eq!(output["action"], "test_combination");
    assert_eq!(output["sources"].as_array().unwrap().len(), 3);
    let replacement: Manifest =
        cli::read(output["candidate"]["manifest"].as_str().unwrap()).unwrap();
    assert_eq!(replacement.base, fixture.main.tip);
    let receipts: Vec<_> = replacement.parts.iter().map(|p| &p.receipt).collect();
    assert_eq!(
        receipts,
        original
            .iter()
            .map(|m| &m.parts[0].receipt)
            .collect::<Vec<_>>()
    );
    assert_eq!(fixture.run(), output);

    let mut opened = output;
    let mut calls = Vec::new();
    publish_parallel(&mut opened, |branch, manifest| {
        calls.push(manifest.train_sha.clone());
        Ok(Pull {
            number: 7,
            branch: branch.into(),
            head: manifest.train_sha.clone(),
        })
    })
    .unwrap();
    assert_eq!(
        calls.as_slice(),
        std::slice::from_ref(&replacement.train_sha)
    );
    assert_eq!(opened["pulls"][0]["head"], replacement.train_sha);
}

#[test]
fn driver_builds_two_parallel_candidates_when_both_capacity_sources_admit_them() {
    let mut fixture = Fixture::new();
    let first = fixture.add("source-one", &[1], Ci::Running);
    let second = fixture.add("source-two", &[2], Ci::Running);
    fixture.request.trains.clear();
    let parts = combine::combine_parts(&[first, second]).unwrap();
    let ready = fixture.data.path().join("ready.json");
    std::fs::write(&ready, serde_json::to_vec(&parts).unwrap()).unwrap();
    fixture.request.admission = Some(Capacity {
        ready,
        free_hosts: 3,
        free_runners: 2,
        publish: false,
    });
    let output = fixture.run();
    assert_eq!(output["action"], "test_parallel");
    let candidates = output["candidates"].as_array().unwrap();
    assert_eq!(candidates.len(), 2);
    for (candidate, part) in candidates.iter().zip(&parts) {
        let manifest: Manifest = cli::read(candidate["manifest"].as_str().unwrap()).unwrap();
        assert_eq!(manifest.parts[0].receipt, part.receipt);
    }
    assert_eq!(fixture.run(), output);
    let expected = output["candidates"][0]["head"].clone();
    let mut opened = output;
    let mut calls = Vec::new();
    publish_parallel(&mut opened, |branch, manifest| {
        calls.push(manifest.train_sha.clone());
        Ok(Pull {
            number: calls.len() as u64,
            branch: branch.into(),
            head: manifest.train_sha.clone(),
        })
    })
    .unwrap();
    assert_eq!(calls.len(), 2);
    assert_ne!(calls[0], calls[1]);
    assert_eq!(opened["pulls"][0]["head"], expected);
}

#[test]
fn parked_review_releases_a_ci_slot_but_retains_its_parts_after_restart() {
    let mut fixture = Fixture::new();
    let parked = fixture.add("parked", &[1], Ci::Green);
    let running = fixture.add("running", &[2], Ci::Running);
    let next = fixture.add("next", &[3], Ci::Running);
    fixture.request.trains.pop();
    let parts = combine::combine_parts(&[parked.clone(), running, next.clone()]).unwrap();
    let ready = fixture.data.path().join("ready.json");
    std::fs::write(&ready, serde_json::to_vec(&parts).unwrap()).unwrap();
    fixture.request.admission = Some(Capacity {
        ready,
        free_hosts: 2,
        free_runners: 2,
        publish: false,
    });

    let home = fixture.data.path();
    let pace_path = home.join("pace.json");
    let mut pace = super::super::train_pace::Pace::read(&pace_path).unwrap();
    assert!(!pace.review_parked(&parked.train_sha, false, fixture.main.at));
    pace.save(&pace_path).unwrap();
    let mut pace = super::super::train_pace::Pace::read(&pace_path).unwrap();
    fixture.main.at += 1800;
    let output = drive_with_pace(
        fixture.fx.path(),
        &fixture.request,
        &fixture.main,
        Some((home, &mut pace)),
    )
    .unwrap();

    assert_eq!(output["parked"][0]["head"], parked.train_sha);
    let candidates = output["candidates"].as_array().unwrap();
    assert_eq!(candidates.len(), 1);
    let replacement: Manifest = cli::read(candidates[0]["manifest"].as_str().unwrap()).unwrap();
    assert_eq!(replacement.parts.len(), 1);
    assert_eq!(replacement.parts[0].receipt, next.parts[0].receipt);
}

#[path = "driver_recovery_tests.rs"]
mod recovery_tests;
