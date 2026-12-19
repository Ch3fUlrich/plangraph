//! Test the candidate evidence at the same boundary the beta hook calls.
use super::*;
use crate::land::build_tests::{g, Fx};
use serde_json::{json, Value};

/// The beta hook refuses each train branch when the driver wrote no admission.
#[test]
fn beta_hook_refuses_a_missing_admission() {
    let main = "a".repeat(40);
    let head = "b".repeat(40);
    for reference in ["refs/heads/beta", "refs/heads/beta-2"] {
        let args = [reference, &main, &main, &head].map(str::to_owned);
        let status = gate_with(&args, |_, _| Ok(None), |_, _| Ok(()), |_| Ok(Vec::new()));
        assert_eq!(status, 1);
    }
}

/// Both supported hook forms forward the frozen train branch to the prior-CI gate.
#[test]
fn beta_hook_uses_candidate_branch_for_prior_ci() {
    let main = "a".repeat(40);
    let candidate = "b".repeat(40);
    let previous_beta = "c".repeat(40);
    let args = ["refs/heads/beta", &previous_beta, &main, &candidate].map(str::to_owned);
    for args in [args.to_vec(), {
        let mut legacy = args.to_vec();
        legacy.splice(2..2, ["python".into(), "gate.py".into()]);
        legacy
    }] {
        let output = gate_with(
            &args,
            |head, base| {
                assert_eq!(head, candidate);
                assert_eq!(base, main);
                Ok(Some("land/train-fixture".into()))
            },
            |branch, head| {
                assert_eq!(branch, "land/train-fixture");
                assert_eq!(head, candidate);
                Ok(())
            },
            |_| Ok(Vec::new()),
        );
        assert_eq!(output, 0);
    }
}

/// Frozen admission still requires the source job proofs when prior CI uses the train branch.
#[test]
fn beta_hook_refuses_an_admitted_candidate_without_source_job_proofs() {
    let fixture = Fx::new();
    let repo = fixture.path();
    let base = fixture.base();
    std::fs::create_dir_all(repo.join(".github/workflows")).unwrap();
    let workflow = ".github/workflows/added.yml";
    let part = fixture.commit(
        &base,
        workflow,
        "jobs:\n  source-job:\n    runs-on: ubuntu-latest\n",
    );
    let head = crate::land::build::build(&fixture.input(
        vec![crate::land::build_tests::part(1, &part, None)],
        "",
        None,
    ))
    .unwrap()
    .manifest
    .unwrap()
    .train_sha;
    let args = ["refs/heads/beta", &base, &base, &head].map(str::to_owned);
    let proof_requested = std::cell::Cell::new(false);
    let status = gate_with(
        &args,
        |_, _| Ok(Some("land/train-fixture".into())),
        |_, _| Ok(()),
        |seen| {
            crate::land::new_ci_jobs::check_with(
                repo,
                &base,
                seen,
                &[&part],
                |path, job, _, source| {
                    assert_eq!((path, job, source), (workflow, "source-job", part.as_str()));
                    proof_requested.set(true);
                    Err("green_job_instances_missing".into())
                },
            )
        },
    );
    assert!(proof_requested.get());
    assert_eq!(status, 1);
}

struct ForgeFixture {
    admission: Admission,
    tree: String,
    main: String,
    part: String,
    success: bool,
    attempt: u64,
    dispatch: bool,
    missing_job: bool,
}

impl Github for ForgeFixture {
    fn pages(&mut self, endpoint: &str, _: Option<&str>) -> Result<Vec<Value>, String> {
        if endpoint.starts_with("commits/") {
            if self.dispatch {
                return Err("commit statuses unavailable for dispatch".into());
            }
            return Ok(vec![json!({
                "context": "ci-full", "creator": {"id": main_gh::ci_publisher()},
                "state": "success", "description": format!("run 4 attempt 1 tree {}", self.tree),
            })]);
        }
        if endpoint.starts_with("actions/workflows/tests.yml/runs?") {
            return if self.dispatch {
                Ok(vec![self.value("actions/runs/4")?])
            } else {
                Ok(Vec::new())
            };
        }
        if endpoint.starts_with("actions/runs/4/attempts/") {
            let matrix = main_gh::matrix_from_toml(main_gh::MATRIX)?;
            return Ok(matrix.tiers["hosted"]
                .keys()
                .skip(usize::from(self.missing_job))
                .enumerate()
                .map(|(index, name)| {
                    json!({
                        "id":index + 1, "run_id":4, "run_attempt":self.attempt,
                        "head_sha":self.admission.head, "name":name, "conclusion":"success"
                    })
                })
                .collect());
        }
        Err(format!("unexpected endpoint {endpoint}"))
    }

    fn page(&mut self, endpoint: &str, field: Option<&str>) -> Result<Vec<Value>, String> {
        self.pages(endpoint, field)
    }

    fn log(&mut self, _: u64) -> Result<String, String> {
        unreachable!()
    }

    fn rerun(&mut self, _: u64) -> Result<(), String> {
        unreachable!()
    }

    fn value(&mut self, endpoint: &str) -> Result<Value, String> {
        let at = &self.admission;
        let same = json!({"full_name": "fixture/example"});
        match endpoint {
            "git/ref/heads/main" => Ok(json!({"object": {"sha": self.main}})),
            "pulls/1" => Ok(json!({"number": 1, "state": "open",
                "head": {"sha": self.part, "repo": same}})),
            "pulls/2" => Ok(json!({"number": 2, "state": "open",
                "head": {"sha": at.head, "ref": at.branch, "repo": same},
                "base": {"ref": "main", "sha": self.main, "repo": same}})),
            "actions/runs/4" => Ok(json!({"id": 4, "repository": same,
                "head_repository": same, "head_sha": at.head, "head_branch": at.branch,
                "path": ".github/workflows/tests.yml", "event": if self.dispatch {"workflow_dispatch"} else {"pull_request"},
                "status": "completed", "conclusion": if self.success { "success" } else { "failure" },
                "run_attempt": self.attempt, "pull_requests": [{"number": 2}]})),
            _ => Err(format!("unexpected endpoint {endpoint}")),
        }
    }
}

/// The driver's writer persists the exact candidate after green CI and refuses other evidence.
#[test]
fn beta_record_freezes_the_green_candidate_and_its_original_parts() {
    let fx = Fx::new();
    let repo = fx.path();
    let base = fx.base();
    let part = fx.commit(&base, "part", "part\n");
    let manifest = crate::land::build::build(&fx.input(
        vec![crate::land::build_tests::part(1, &part, None)],
        "",
        None,
    ))
    .unwrap()
    .manifest
    .unwrap();
    let head = &manifest.train_sha;
    let branch = "land/train-fixture";
    let expected = Admission {
        head: head.clone(),
        main: base.clone(),
        branch: branch.into(),
        pull: 2,
        parts: vec![(1, part.clone())],
    };
    let candidate = super::super::tick_forge::Pull {
        number: 2,
        branch: branch.into(),
        head: head.clone(),
    };
    let mut forge = ForgeFixture {
        admission: expected.clone(),
        tree: g(repo, &["rev-parse", &format!("{head}^{{tree}}")]),
        main: base.clone(),
        part: part.clone(),
        success: false,
        attempt: 1,
        dispatch: false,
        missing_job: false,
    };
    let save = |forge: &mut ForgeFixture, candidates: &[super::super::tick_forge::Pull]| {
        record_with(
            repo,
            &base,
            branch,
            &manifest,
            "fixture/example",
            forge,
            candidates,
        )
    };
    let receipt = path(repo, head).unwrap();
    assert!(save(&mut forge, &[])
        .unwrap_err()
        .contains("open CI candidate"));
    assert!(save(&mut forge, std::slice::from_ref(&candidate))
        .unwrap_err()
        .contains("green full CI"));
    assert!(!receipt.exists());
    assert!(!delivery::heads(repo).unwrap().contains_key(head));

    forge.success = true;
    for _ in 0..2 {
        save(&mut forge, std::slice::from_ref(&candidate)).unwrap();
        assert_eq!(read(&receipt).unwrap(), Some(expected.clone()));
        assert_eq!(
            delivery::heads(repo).unwrap()[head].as_slice(),
            std::slice::from_ref(&part)
        );
    }
    let changed = super::super::tick_forge::Pull {
        number: 3,
        ..candidate.clone()
    };
    assert!(save(&mut forge, &[candidate, changed])
        .unwrap_err()
        .contains("ambiguous"));
    assert_eq!(read(&receipt).unwrap(), Some(expected));
}

/// A green run and exact accepted part admit the candidate; drift or extra history refuses it.
#[test]
fn pre_push_beta_requires_frozen_parts_and_exact_green_ci() {
    let fx = Fx::new();
    let repo = fx.path();
    let base = fx.base();
    let part = fx.commit(&base, "part", "part\n");
    let built = crate::land::build::build(&fx.input(
        vec![crate::land::build_tests::part(1, &part, None)],
        "",
        None,
    ))
    .unwrap()
    .manifest
    .unwrap();
    let head = built.train_sha;
    let tree = g(repo, &["rev-parse", &format!("{head}^{{tree}}")]);
    let admission = Admission {
        head: head.clone(),
        main: base.clone(),
        branch: "land/train-fixture".into(),
        pull: 2,
        parts: vec![(1, part.clone())],
    };
    let mut forge = ForgeFixture {
        admission: admission.clone(),
        tree,
        main: base.clone(),
        part: part.clone(),
        success: true,
        attempt: 1,
        dispatch: false,
        missing_job: false,
    };
    assert!(verify(
        repo,
        &admission,
        &head,
        &base,
        "fixture/example",
        &mut forge
    )
    .is_ok());
    let extra = fx.commit(&head, "extra", "extra\n");
    assert!(verify(
        repo,
        &admission,
        &extra,
        &base,
        "fixture/example",
        &mut forge
    )
    .is_err());
    forge.part = fx.commit(&part, "moved", "moved\n");
    assert!(verify(
        repo,
        &admission,
        &head,
        &base,
        "fixture/example",
        &mut forge
    )
    .unwrap_err()
    .contains("moved"));
    forge.part = part.clone();
    forge.success = false;
    assert!(verify(
        repo,
        &admission,
        &head,
        &base,
        "fixture/example",
        &mut forge
    )
    .is_err());
    forge.success = true;
    forge.attempt = 2;
    assert!(verify(
        repo,
        &admission,
        &head,
        &base,
        "fixture/example",
        &mut forge
    )
    .is_err());
    forge.attempt = 1;
    forge.dispatch = true;
    assert!(verify(
        repo,
        &admission,
        &head,
        &base,
        "fixture/example",
        &mut forge
    )
    .is_ok());
    forge.missing_job = true;
    assert!(verify(
        repo,
        &admission,
        &head,
        &base,
        "fixture/example",
        &mut forge
    )
    .is_err());
    // If the part lands elsewhere while this candidate is queued, it cannot be admitted again.
    forge.main = part.clone();
    let stale = Admission {
        main: part.clone(),
        ..admission
    };
    assert!(
        verify(repo, &stale, &head, &part, "fixture/example", &mut forge)
            .unwrap_err()
            .contains("already landed")
    );
}
