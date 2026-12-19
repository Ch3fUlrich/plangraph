use super::go_verify::*;
use super::main_state::{Blocking, State};

const BASE: &str = "b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0";
const HEAD: &str = "a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1";
const TREE: &str = "7777777777777777777777777777777777777777";

pub(super) fn pins() -> Pins {
    Pins::protected().unwrap()
}

fn jobs(pins: &Pins, tier: &str, attempt: u32) -> Vec<GoJob> {
    pins.matrix.tiers[tier]
        .keys()
        .map(|name| GoJob {
            name: name.clone(),
            conclusion: Some("success".into()),
            attempt,
        })
        .collect()
}

/// The evidence of a green train: every part of it agrees on repository, pull request, base, head, tree,
/// manifest, run and attempt.
pub(super) fn green() -> Evidence {
    let p = pins();
    Evidence {
        repo: "owner/name".into(),
        pr: 9,
        base: BASE.into(),
        head: HEAD.into(),
        tree: TREE.into(),
        manifest: "m1".into(),
        observed: Observed {
            repo: "owner/name".into(),
            pr: 9,
            pr_head: HEAD.into(),
            pr_base: BASE.into(),
            main_tip: BASE.into(),
        },
        replay: Replay {
            main_in: None,
            verified: true,
            base: BASE.into(),
            train_sha: HEAD.into(),
            manifest: "m1".into(),
        },
        ci: Ci {
            repo: "owner/name".into(),
            workflow: WORKFLOW_PATH.into(),
            workflow_sha256: p.workflow_sha256.clone(),
            event: EVENT.into(),
            run_id: 5,
            attempt: 2,
            latest_attempt: 2,
            head: HEAD.into(),
            tree: TREE.into(),
            tier: "self".into(),
            jobs: jobs(&p, "self", 2),
        },
        approvals: vec![Approval {
            d_id: "D-100".into(),
            repo: "owner/name".into(),
            pr: 9,
            head: HEAD.into(),
            migration: None,
            computed: None,
        }],
        delta: Some(DeltaAcceptance {
            run_id: format!("run-{}", "ab".repeat(16)),
            head: HEAD.into(),
            manifest: "m1".into(),
            accepted: true,
        }),
        changed_paths: vec!["rust/plangraph-cli/src/lib.rs".into(), "docs/x.md".into()],
        grants: vec![],
        main: State::Green,
        keeper_schema: KeeperSchema { base: 27, head: 27 },
    }
}

pub(super) fn codes(e: &Evidence) -> Vec<&'static str> {
    verify(e, &pins()).iter().map(|r| r.code).collect()
}

#[test]
fn a_green_train_is_accepted() {
    assert_eq!(codes(&green()), Vec::<&str>::new());
    let hosted = {
        let mut e = green();
        e.ci.tier = "hosted".into();
        e.ci.jobs = jobs(&pins(), "hosted", 2);
        e
    };
    assert_eq!(codes(&hosted), Vec::<&str>::new());
}

#[test]
fn a_moved_head_a_stale_base_and_another_repository_are_refused() {
    let mut e = green();
    e.observed.pr_head = "c".repeat(40);
    assert_eq!(codes(&e), ["moved_head"]);
    let mut e = green();
    e.observed.main_tip = "d".repeat(40);
    assert_eq!(codes(&e), ["stale_base"]);
    let mut e = green();
    e.observed.repo = "other/name".into();
    assert_eq!(codes(&e), ["wrong_repository"]);
    let mut e = green();
    e.replay.manifest = "m2".into();
    assert_eq!(codes(&e), ["replay_mismatch"]);
}

#[test]
fn a_skipped_required_job_and_a_missing_shard_are_refused_by_name() {
    let required = "Rust cross check and doc tests";
    let mut e = green();
    e.ci.jobs
        .iter_mut()
        .find(|j| j.name == required)
        .unwrap()
        .conclusion = Some("skipped".into());
    let r = verify(&e, &pins());
    assert_eq!(
        (r[0].code, r[0].detail.as_str()),
        ("job_not_green", required)
    );
    let shard = "Python tests, general (shard 3 of 4)";
    let mut e = green();
    e.ci.jobs.retain(|j| j.name != shard);
    let r = verify(&e, &pins());
    assert_eq!((r[0].code, r[0].detail.as_str()), ("job_missing", shard));
    // The hosted tier also requires the fourth Postgres shard.
    let mut e = green();
    e.ci.tier = "hosted".into();
    e.ci.jobs = jobs(&pins(), "hosted", 2);
    let shard = "Python tests, Postgres keeper: contract and storage (shard 4 of 4)";
    e.ci.jobs.retain(|j| j.name != shard);
    let r = verify(&e, &pins());
    assert_eq!((r[0].code, r[0].detail.as_str()), ("job_missing", shard));
}

#[test]
fn a_mixed_or_superseded_attempt_is_refused() {
    let mut e = green();
    e.ci.jobs[0].attempt = 1;
    assert_eq!(codes(&e), ["mixed_attempt"]);
    let mut e = green();
    e.ci.latest_attempt = 3;
    assert_eq!(codes(&e), ["stale_attempt"]);
}

#[test]
fn the_workflow_event_and_binding_are_pinned() {
    let mut e = green();
    e.ci.workflow_sha256 = "0".repeat(64);
    assert_eq!(codes(&e), ["workflow_unpinned"]);
    let mut e = green();
    e.ci.event = "push".into();
    assert_eq!(codes(&e), ["workflow_unpinned"]);
    let mut e = green();
    e.ci.tree = "e".repeat(40);
    assert_eq!(codes(&e), ["ci_unbound"]);
    let mut e = green();
    e.ci.tier = "fast".into();
    assert_eq!(codes(&e), ["tier_unknown"]);
}

#[test]
fn approval_and_delta_acceptance_are_bound_to_the_exact_head() {
    let mut e = green();
    e.approvals[0].head = "c".repeat(40);
    assert_eq!(codes(&e), ["approval_missing"]);
    let mut e = green();
    e.approvals[0].d_id = "GO".into();
    assert_eq!(codes(&e), ["approval_missing"]);
    let mut e = green();
    e.delta = None;
    assert_eq!(codes(&e), ["delta_missing"]);
    let mut e = green();
    e.delta.as_mut().unwrap().accepted = false;
    assert_eq!(codes(&e), ["delta_missing"]);
    let mut e = green();
    e.delta.as_mut().unwrap().head = "c".repeat(40);
    assert_eq!(codes(&e), ["delta_unbound"]);
}

/// Candidate verification computes eligibility before an ordinary GO row exists.
#[test]
fn computed_go_candidates_still_need_migration_authorization() {
    let mut e = green();
    e.approvals.clear();
    assert!(super::go_verify::verify_candidate(&e, &pins()).is_empty());
    assert_eq!(codes(&e), ["approval_missing"]);
    e.keeper_schema.head += 1;
    let refusals = super::go_verify::verify_candidate(&e, &pins());
    assert_eq!(
        refusals.iter().map(|row| row.code).collect::<Vec<_>>(),
        ["migration_missing"]
    );
}

#[test]
fn an_operator_class_path_needs_a_grant_for_this_head() {
    for path in [
        "tools/ci_commit_gate.py",
        ".github/workflows/tests.yml",
        "tools/gate_wiring_check.py",
        "sub/dir/.gitattributes",
        "deploy/ci-watch/matrix.toml",
        "rust/plangraph-cli/src/land/go_verify.rs",
    ] {
        let mut e = green();
        e.changed_paths.push(path.into());
        assert_eq!(codes(&e), ["operator_path_unauthorized"], "{path}");
        e.grants.push(Grant {
            d_id: "D-7".into(),
            prefix: path.into(),
            head: HEAD.into(),
        });
        assert!(codes(&e).is_empty(), "{path}");
        e.grants[0].head = "c".repeat(40);
        assert_eq!(
            codes(&e),
            ["operator_path_unauthorized"],
            "{path}: grant of another head"
        );
    }
    let mut e = green();
    e.changed_paths.push(".github/workflows/x.yml".into());
    e.grants.push(Grant {
        d_id: "D-7".into(),
        prefix: ".github/workflows/".into(),
        head: HEAD.into(),
    });
    assert!(codes(&e).is_empty());
    e.grants[0].d_id = "ok".into();
    assert_eq!(codes(&e), ["operator_path_unauthorized"]);
}

#[test]
fn a_red_or_pending_main_is_refused_and_every_reason_is_reported() {
    let mut e = green();
    e.main = State::Red {
        blocking: vec![Blocking {
            run: 1,
            event: "push".into(),
            attempt: 1,
            stalled: false,
            failures: vec![],
        }],
    };
    assert_eq!(codes(&e), ["main_not_green"]);
    e.main = State::Pending;
    e.delta = None;
    e.observed.pr_head = "c".repeat(40);
    assert_eq!(codes(&e), ["moved_head", "delta_missing", "main_not_green"]);
}

#[test]
fn the_pinned_workflow_digest_is_the_digest_of_the_tests_workflow() {
    let text = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../.github/workflows/tests.yml"
    ))
    .unwrap();
    use sha2::{Digest, Sha256};
    assert_eq!(
        pins().workflow_sha256,
        format!("{:x}", Sha256::digest(text.as_bytes()))
    );
}

#[test]
fn the_cli_prints_one_line_for_green_evidence_and_every_refusal_otherwise() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("e.json");
    let flags = |p: &std::path::Path| {
        std::collections::BTreeMap::from([("evidence".to_string(), p.display().to_string())])
    };
    std::fs::write(&file, serde_json::to_vec(&green()).unwrap()).unwrap();
    let line = super::go_verify::run_cli(&flags(&file)).unwrap();
    assert!(line[0].starts_with("GO-VERIFIED owner/name #9 base "));
    let mut e = green();
    e.delta = None;
    e.observed.main_tip = "d".repeat(40);
    std::fs::write(&file, serde_json::to_vec(&e).unwrap()).unwrap();
    let err = super::go_verify::run_cli(&flags(&file)).unwrap_err();
    assert!(
        err.contains("stale_base") && err.contains("delta_missing"),
        "{err}"
    );
}

#[test]
fn the_cli_refuses_a_fixture_with_a_skipped_required_job() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("e.json");
    let required = "Rust cross check and doc tests";
    let mut e = green();
    e.ci.jobs
        .iter_mut()
        .find(|j| j.name == required)
        .unwrap()
        .conclusion = Some("skipped".into());
    std::fs::write(&file, serde_json::to_vec(&e).unwrap()).unwrap();
    let flags =
        std::collections::BTreeMap::from([("evidence".to_string(), file.display().to_string())]);
    let err = super::go_verify::run_cli(&flags).unwrap_err();
    assert!(err.starts_with("go refused:"), "{err}");
    assert!(err.contains(&format!("job_not_green: {required}")), "{err}");
}

#[test]
fn remerge_proof_must_bind_the_current_main_head_and_original_base() {
    let new_main = "f".repeat(40);
    let mut data = serde_json::to_value(green()).unwrap();
    data["observed"]["main_tip"] = serde_json::json!(new_main);
    data["observed"]["pr_base"] = serde_json::json!(new_main);
    data["replay"]["main_in"] = serde_json::json!(new_main);
    let read = |data| serde_json::from_value::<Evidence>(data).unwrap();
    assert!(codes(&read(data.clone())).is_empty());
    data["replay"]["main_in"] = serde_json::json!(BASE);
    assert_eq!(codes(&read(data.clone())), ["stale_base"]);
    data["replay"]["main_in"] = serde_json::json!(new_main);
    data["replay"]["base"] = serde_json::json!(new_main);
    assert_eq!(
        codes(&read(data.clone())),
        ["stale_base", "replay_mismatch"]
    );
    data["replay"]["base"] = serde_json::json!(BASE);
    data["replay"]["train_sha"] = serde_json::json!(BASE);
    assert_eq!(
        codes(&read(data.clone())),
        ["stale_base", "replay_mismatch"]
    );
    data["replay"]["train_sha"] = serde_json::json!(HEAD);
    data["observed"]["pr_base"] = serde_json::json!(BASE);
    assert_eq!(codes(&read(data.clone())), ["stale_base"]);
    data["observed"]["main_tip"] = serde_json::json!(BASE);
    assert_eq!(codes(&read(data)), ["stale_base"]);
}

#[test]
fn verified_remerge_exports_go_evidence_for_its_exact_train() {
    use crate::land::{
        build::{build, publish},
        build_tests::{g, part, Fx},
        git::POLICY_VERSION,
        train::{BuildOpen, Freeze, Manifest},
    };

    let fixture = Fx::new();
    let repo = fixture.path();
    let base = fixture.base();
    let part_head = fixture.commit(&base, "part.txt", "part\n");
    let parts = vec![part(1, &part_head, None)];
    let build = build(&fixture.input(parts.clone(), "", None)).unwrap();
    let manifest = build.manifest.unwrap();
    publish(repo, "land/train-fixture", &manifest).unwrap();
    let main = fixture.commit(&base, "landed.txt", "landed\n");
    g(repo, &["update-ref", "refs/remotes/origin/main", &main]);
    g(repo, &["checkout", "--detach", &manifest.train_sha]);
    g(repo, &["merge", "--no-ff", "-m", "Merge main", &main]);
    let head = g(repo, &["rev-parse", "HEAD"]);
    let next = Manifest {
        train_sha: head.clone(),
        ..manifest
    };
    let freeze = Freeze {
        policy_version: POLICY_VERSION.into(),
        base: base.clone(),
        grant_digest: "fixture".into(),
        selection: parts.clone(),
    };
    let open = BuildOpen {
        build: next.build.clone(),
        policy_version: freeze.policy_version.clone(),
        base: base.clone(),
        grant_digest: freeze.grant_digest.clone(),
        snapshot_position: 1,
    };
    let proof = tempfile::tempdir().unwrap();
    let mut args = vec!["verify".into(), "--repo".into(), repo.display().to_string()];
    for (label, bytes) in [
        ("manifest", serde_json::to_vec(&next).unwrap()),
        ("parts", serde_json::to_vec(&parts).unwrap()),
        ("freeze", serde_json::to_vec(&freeze).unwrap()),
        ("open", serde_json::to_vec(&open).unwrap()),
        ("result", serde_json::to_vec(&build.result).unwrap()),
    ] {
        let path = proof.path().join(label);
        std::fs::write(&path, bytes).unwrap();
        args.extend([format!("--{label}"), path.display().to_string()]);
    }
    let out = proof.path().join("replay");
    args.extend(["--replay-out".into(), out.display().to_string()]);
    assert_eq!(crate::land::cli::run(repo, &args), 0);
    let replay: Replay = serde_json::from_slice(&std::fs::read(&out).unwrap()).unwrap();
    assert_eq!(replay.main_in.as_ref(), Some(&main));
    assert_eq!(replay.base, base);
    assert_eq!(replay.train_sha, head);

    let mut e = green();
    e.base = base;
    e.head = head.clone();
    e.observed.pr_head = head.clone();
    e.observed.main_tip = main.clone();
    e.observed.pr_base = main;
    e.ci.head = head.clone();
    e.tree = g(repo, &["rev-parse", "HEAD^{tree}"]);
    e.ci.tree = e.tree.clone();
    e.approvals[0].head = head.clone();
    let delta = e.delta.as_mut().unwrap();
    delta.head = head;
    delta.manifest = replay.manifest.clone();
    e.manifest = replay.manifest.clone();
    e.replay = replay;
    assert!(codes(&e).is_empty());
}

/// The policy job pinned by the protected base must pass in every full tier.
#[test]
fn a_failed_or_missing_job_that_hosts_the_early_policy_checks_is_refused_by_name() {
    let pins = pins();
    let name = "New code is Rust";
    for tier in ["self", "hosted"] {
        let mut e = green();
        e.ci.tier = tier.into();
        e.ci.jobs = jobs(&pins, tier, 2);
        e.ci.jobs
            .iter_mut()
            .find(|j| j.name == name)
            .unwrap_or_else(|| panic!("{name} is not in tier {tier}"))
            .conclusion = Some("failure".into());
        let r = verify(&e, &pins);
        assert_eq!((r[0].code, r[0].detail.as_str()), ("job_not_green", name));
        e.ci.jobs.retain(|j| j.name != name);
        let r = verify(&e, &pins);
        assert_eq!((r[0].code, r[0].detail.as_str()), ("job_missing", name));
    }
}

/// The jobs that run beside the suites and that ci-gate reads on top of the Python job list: the pinned matrix
/// names them, so a run without one, or with one that did not succeed, is refused by name in every full tier.
const ADDED_JOBS: [&str; 6] = [
    "Rust lint: fmt and clippy",
    "Rust cross check and doc tests",
    "Rust worker admission-policy guard tests",
    "Fleet projection helper (one release build)",
    "Rust worker crate: fmt, clippy, tests",
    "Rust worker crate: tests (shard 2 of 2)",
];

#[test]
fn a_failed_or_missing_added_job_is_refused_by_name() {
    for tier in ["self", "hosted"] {
        for name in ADDED_JOBS {
            let mut e = green();
            e.ci.tier = tier.into();
            e.ci.jobs = jobs(&pins(), tier, 2);
            e.ci.jobs
                .iter_mut()
                .find(|j| j.name == name)
                .unwrap_or_else(|| panic!("{name} is not in tier {tier}"))
                .conclusion = Some("failure".into());
            let r = verify(&e, &pins());
            assert_eq!((r[0].code, r[0].detail.as_str()), ("job_not_green", name));
            e.ci.jobs.retain(|j| j.name != name);
            let r = verify(&e, &pins());
            assert_eq!((r[0].code, r[0].detail.as_str()), ("job_missing", name));
        }
    }
}

/// An optional Windows leg cannot refuse a complete required Linux matrix.
#[test]
fn optional_windows_jobs_do_not_block_the_go_verdict() {
    let mut evidence = green();
    let mut optional = evidence.ci.jobs[0].clone();
    optional.name = "Rust spawner and worker core tests on Windows".into();
    optional.conclusion = Some("skipped".into());
    evidence.ci.jobs.push(optional);
    assert!(codes(&evidence).is_empty());
}
