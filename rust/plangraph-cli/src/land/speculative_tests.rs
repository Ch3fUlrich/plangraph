use super::build::{build, verify_manifest};
use super::build_tests::{g, part, Fx};
use super::cli::{build_train, run_inner, Build};
use super::git;
use super::main_state::State;
use super::speculative::{
    evaluate_speculative_land, load_predecessor, LandDecision, PrState, PredecessorPrStatus,
};
use super::train::{BuildOpen, Manifest, Predecessor};
use std::path::Path;

fn write_batch_manifest(repo: &Path, name: &str, value: &serde_json::Value) {
    let dir = repo.join(".git/merge-batch");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join(format!("{name}.json")),
        serde_json::to_vec_pretty(value).unwrap(),
    )
    .unwrap();
}

fn merge_commit_no_ff(repo: &Path, onto: &str, branch_head: &str, msg: &str) -> String {
    g(repo, &["checkout", "-q", "--detach", onto]);
    g(repo, &["merge", "--no-ff", "-q", "-m", msg, branch_head]);
    let sha = g(repo, &["rev-parse", "HEAD"]);
    g(repo, &["checkout", "-q", "main"]);
    sha
}

fn read_telemetry(dir: &Path) -> Vec<serde_json::Value> {
    let raw = std::fs::read_to_string(dir.join("speculative-trains.jsonl")).unwrap();
    raw.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn eval(
    fx: &Fx,
    pred: &Predecessor,
    state: PrState,
    merge_commit: Option<String>,
    main_tip: &str,
    telemetry: &Path,
) -> LandDecision {
    evaluate_speculative_land(
        fx.path(),
        "t2",
        None,
        pred,
        &PredecessorPrStatus {
            state,
            merge_commit,
        },
        main_tip,
        Some(telemetry),
    )
    .unwrap()
}

#[test]
fn ordinary_build_still_refuses_stale_base() {
    let fx = Fx::new();
    let a = fx.commit(&fx.base(), "a.txt", "a\n");
    let out = tempfile::tempdir().unwrap();
    let job = Build {
        repo: fx.path().to_owned(),
        base: fx.base(),
        name: "b1".into(),
        parts: vec![part(1, &a, None)],
        attributes: String::new(),
        cap: None,
        out: out.path().to_owned(),
        branch: "land/train-b1".into(),
        resolutions: vec![],
        protected: vec![],
        predecessor: None,
        open: BuildOpen {
            build: "b1".into(),
            policy_version: git::POLICY_VERSION.into(),
            base: fx.base(),
            grant_digest: "g".into(),
            snapshot_position: 1,
        },
    };
    let err = build_train(&job, &State::Green, &"0".repeat(40)).unwrap_err();
    assert!(err.starts_with("stale_base"), "{err}");
}

#[test]
fn speculative_build_records_predecessor_and_bypasses_tip_only_for_matching_head() {
    let fx = Fx::new();
    let m0 = fx.base();
    let p1 = fx.commit(&m0, "p1.txt", "p1\n");
    let t1 = build(&fx.input(vec![part(1, &p1, None)], "", None))
        .unwrap()
        .manifest
        .unwrap();
    let h1 = t1.train_sha.clone();

    let p2 = fx.commit(&m0, "p2.txt", "p2\n");
    let out = tempfile::tempdir().unwrap();
    let pred = Predecessor {
        name: "t1".into(),
        head: h1.clone(),
        pr: 100,
    };

    // Base must equal predecessor head when predecessor is set.
    let mismatched = Build {
        repo: fx.path().to_owned(),
        base: m0.clone(),
        name: "t2".into(),
        parts: vec![part(2, &p2, None)],
        attributes: String::new(),
        cap: None,
        out: out.path().to_owned(),
        branch: "land/train-t2".into(),
        resolutions: vec![],
        protected: vec![],
        predecessor: Some(pred.clone()),
        open: BuildOpen {
            build: "t2".into(),
            policy_version: git::POLICY_VERSION.into(),
            base: m0.clone(),
            grant_digest: "g".into(),
            snapshot_position: 2,
        },
    };
    let err = build_train(&mismatched, &State::Green, &m0).unwrap_err();
    assert!(err.contains("predecessor_base_mismatch"), "{err}");

    let job = Build {
        base: h1.clone(),
        open: BuildOpen {
            base: h1.clone(),
            ..mismatched.open.clone()
        },
        ..mismatched
    };
    let lines = build_train(&job, &State::Green, &m0).unwrap();
    assert!(lines[0].contains("1 merged"), "{lines:?}");
    let manifest: Manifest =
        serde_json::from_slice(&std::fs::read(out.path().join("t2.manifest.json")).unwrap())
            .unwrap();
    assert_eq!(manifest.base, h1);
    assert_eq!(manifest.predecessor.as_ref(), Some(&pred));
    verify_manifest(fx.path(), &manifest, &[part(2, &p2, None)]).unwrap();
}

#[test]
fn load_predecessor_requires_pushed_train_with_head_and_pr() {
    let fx = Fx::new();
    let h1 = fx.commit(&fx.base(), "p1.txt", "p1\n");
    write_batch_manifest(
        fx.path(),
        "t1",
        &serde_json::json!({
            "name": "t1",
            "status": "built",
            "branch": "batch/t1",
            "base": "main",
            "base_head": fx.base(),
            "head": h1,
            "pr": null,
        }),
    );
    let err = load_predecessor(fx.path(), "t1", None).unwrap_err();
    assert!(err.contains("predecessor_not_pushed"), "{err}");

    write_batch_manifest(
        fx.path(),
        "t1",
        &serde_json::json!({
            "name": "t1",
            "repo": "owner/proj",
            "status": "pushed",
            "branch": "batch/t1",
            "base": "main",
            "base_head": fx.base(),
            "head": h1,
            "pr": 100,
        }),
    );
    let loaded = load_predecessor(fx.path(), "t1", Some("owner/proj")).unwrap();
    assert_eq!(
        loaded.predecessor,
        Predecessor {
            name: "t1".into(),
            head: h1.clone(),
            pr: 100,
        }
    );
    assert_eq!(loaded.branch, "batch/t1");
    assert_eq!(loaded.base_head, h1);
}

#[test]
fn speculative_land_refuses_while_predecessor_is_open() {
    let fx = Fx::new();
    let m0 = fx.base();
    let p1 = fx.commit(&m0, "p1.txt", "p1\n");
    let h1 = build(&fx.input(vec![part(1, &p1, None)], "", None))
        .unwrap()
        .manifest
        .unwrap()
        .train_sha;
    let pred = Predecessor {
        name: "t1".into(),
        head: h1,
        pr: 100,
    };
    let telemetry = tempfile::tempdir().unwrap();
    match eval(&fx, &pred, PrState::Open, None, &m0, telemetry.path()) {
        LandDecision::Refuse { code, .. } => assert_eq!(code, "predecessor_open"),
        other => panic!("expected refuse, got {other:?}"),
    }
    let rows = read_telemetry(telemetry.path());
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["decision"], "refuse");
    assert_eq!(rows[0]["reason"], "predecessor_open");
}

#[test]
fn speculative_land_accepts_after_predecessor_merge_when_trees_are_equal() {
    let fx = Fx::new();
    let m0 = fx.base();
    let p1 = fx.commit(&m0, "p1.txt", "p1\n");
    let h1 = build(&fx.input(vec![part(1, &p1, None)], "", None))
        .unwrap()
        .manifest
        .unwrap()
        .train_sha;
    let m1 = merge_commit_no_ff(fx.path(), &m0, &h1, "batch t1: #1 (#100)");
    g(fx.path(), &["update-ref", "refs/heads/main", &m1]);

    let pred = Predecessor {
        name: "t1".into(),
        head: h1.clone(),
        pr: 100,
    };
    let telemetry = tempfile::tempdir().unwrap();
    match eval(
        &fx,
        &pred,
        PrState::Merged,
        Some(m1.clone()),
        &m1,
        telemetry.path(),
    ) {
        LandDecision::Accept {
            merge_commit, tree, ..
        } => {
            assert_eq!(merge_commit, m1);
            assert_eq!(
                tree,
                g(fx.path(), &["rev-parse", &format!("{h1}^{{tree}}")])
            );
        }
        other => panic!("expected accept, got {other:?}"),
    }
    // Tested-ff fast-forward: GitHub may mark PR merged with no mergeCommit while main tip == pred.head.
    match eval(&fx, &pred, PrState::Merged, None, &h1, telemetry.path()) {
        LandDecision::Accept { merge_commit, .. } => assert_eq!(merge_commit, h1),
        other => panic!("expected fast-forward accept at pred.head, got {other:?}"),
    }
    // Merged without mergeCommit while main is not pred.head remains pending/refused.
    match eval(&fx, &pred, PrState::Merged, None, &m0, telemetry.path()) {
        LandDecision::Refuse { code, .. } => assert_eq!(code, "predecessor_merge_pending"),
        other => panic!("expected refuse pending, got {other:?}"),
    }
    let rows = read_telemetry(telemetry.path());
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["decision"], "accept");
    assert_eq!(rows[0]["main_tip"], m1);
}

#[test]
fn speculative_land_discards_when_main_moved_past_merge_or_trees_differ() {
    let fx = Fx::new();
    let m0 = fx.base();
    let p1 = fx.commit(&m0, "p1.txt", "p1\n");
    let h1 = build(&fx.input(vec![part(1, &p1, None)], "", None))
        .unwrap()
        .manifest
        .unwrap()
        .train_sha;
    let m1 = merge_commit_no_ff(fx.path(), &m0, &h1, "batch t1: #1 (#100)");
    let m2 = fx.commit(&m1, "interloper.txt", "moved past merge\n");
    let pred = Predecessor {
        name: "t1".into(),
        head: h1.clone(),
        pr: 100,
    };
    let telemetry = tempfile::tempdir().unwrap();

    // Case 1: main moved past predecessor merge commit M1.
    match eval(&fx, &pred, PrState::Merged, Some(m1), &m2, telemetry.path()) {
        LandDecision::Discard { code, .. } => assert_eq!(code, "main_moved"),
        other => panic!("expected discard, got {other:?}"),
    }

    // Case 2: main's tip is the predecessor merge commit, but main had another change so trees differ.
    let m0_extra = fx.commit(&m0, "extra.txt", "extra on main\n");
    let m1_diff = merge_commit_no_ff(fx.path(), &m0_extra, &h1, "batch t1: #1 (#100)");
    match eval(
        &fx,
        &pred,
        PrState::Merged,
        Some(m1_diff.clone()),
        &m1_diff,
        telemetry.path(),
    ) {
        LandDecision::Discard { code, .. } => assert_eq!(code, "tree_mismatch"),
        other => panic!("expected discard, got {other:?}"),
    }

    // Case 3: predecessor closed without merging.
    match eval(&fx, &pred, PrState::Closed, None, &m0, telemetry.path()) {
        LandDecision::Discard { code, .. } => assert_eq!(code, "predecessor_closed"),
        other => panic!("expected discard, got {other:?}"),
    }

    let rows = read_telemetry(telemetry.path());
    assert_eq!(rows.len(), 3);
    assert!(rows.iter().all(|r| r["decision"] == "discard"));
}

#[test]
fn speculative_cli_subcommands_round_trip_in_temp_repo() {
    let fx = Fx::new();
    let m0 = fx.base();
    let p1 = fx.commit(&m0, "p1.txt", "p1\n");
    let h1 = build(&fx.input(vec![part(1, &p1, None)], "", None))
        .unwrap()
        .manifest
        .unwrap()
        .train_sha;
    write_batch_manifest(
        fx.path(),
        "t1",
        &serde_json::json!({
            "name": "t1", "repo": "owner/proj", "status": "pushed",
            "branch": "batch/t1", "base": "main", "base_head": m0, "head": h1, "pr": 100,
        }),
    );

    let python = || crate::base_fresh::python_command(None);
    let home = tempfile::tempdir().unwrap();
    let args: Vec<String> = [
        "speculative-base",
        "--repo",
        fx.path().to_str().unwrap(),
        "--on",
        "t1",
        "--train",
        "t2",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    let out = run_inner(home.path(), &args, &python).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&out[0]).unwrap();
    assert_eq!(parsed["predecessor"]["name"], "t1");
    assert_eq!(parsed["predecessor"]["head"], h1);
    assert_eq!(parsed["predecessor"]["pr"], 100);
    assert_eq!(parsed["branch"], "batch/t1");
    let tel = read_telemetry(&home.path().join(".local/share/plangraph/telemetry"));
    assert_eq!(tel[0]["train"], "t2");

    let m1 = merge_commit_no_ff(fx.path(), &m0, &h1, "batch t1: #1 (#100)");
    let manifest_path = fx.path().join(".git/merge-batch/t2.json");
    write_batch_manifest(
        fx.path(),
        "t2",
        &serde_json::json!({
            "name": "t2", "head": h1, "predecessor": {"name": "t1", "head": h1, "pr": 100},
        }),
    );
    let land_args: Vec<String> = [
        "speculative-land",
        "--repo",
        fx.path().to_str().unwrap(),
        "--manifest",
        manifest_path.to_str().unwrap(),
        "--pr-state",
        "merged",
        "--merge-commit",
        &m1,
        "--main-tip",
        &m1,
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    let land_out = run_inner(home.path(), &land_args, &python).unwrap();
    let land_json: serde_json::Value = serde_json::from_str(&land_out[0]).unwrap();
    assert_eq!(land_json["decision"], "accept");
    assert_eq!(land_json["merge_commit"], m1);
}
