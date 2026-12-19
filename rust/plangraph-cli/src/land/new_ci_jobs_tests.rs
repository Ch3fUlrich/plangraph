use super::*;
use crate::land::build_tests::{g, Fx};

/// The production chain command must refuse an added workflow job without branch proof.
#[test]
fn train_push_requires_exact_green_job_attempt_for_each_addition() {
    let fixture = Fx::new();
    let repo = fixture.path();
    let base = fixture.base();
    g(repo, &["update-ref", "refs/remotes/origin/main", &base]);
    std::fs::create_dir_all(repo.join(".github/workflows")).unwrap();
    let part = fixture.commit(
        &base,
        ".github/workflows/new.yml",
        "jobs:\n  added:\n    runs-on: ubuntu-latest\n",
    );
    g(repo, &["checkout", "--detach", &base]);
    g(repo, &["merge", "--no-ff", "-m", "Train fixture", &part]);
    let head = g(repo, &["rev-parse", "HEAD"]);
    let order = repo.join("fixture.heads");
    std::fs::write(&order, &part).unwrap();
    let slug = "owner/repo";
    let workflow = ".github/workflows/new.yml";
    let pulls = [serde_json::json!({
        "head":{"sha":part,"ref":"lane/source","repo":{"full_name":slug}}
    })];
    let mut forge = Forge {
        run: serde_json::json!({
            "id":8, "run_attempt":2, "head_sha":part, "status":"completed",
            "head_branch":"lane/foreign", "repository":{"full_name":slug},
            "head_repository":{"full_name":slug}, "path":workflow, "event":"pull_request",
        }),
        jobs: serde_json::json!({"total_count":1,"jobs":[{
            "id":21,"name":"added","run_id":8,"run_attempt":2,"head_sha":part,
            "status":"completed","conclusion":"failure",
        }]}),
    };
    let check = |forge: &mut Forge| {
        super::super::chain::check_push_chain_with(
            repo,
            &head,
            &order,
            |repo, base, head, parts| {
                check_with(repo, base, head, parts, |path, key, names, sha| {
                    assert_eq!(sha, part);
                    green(forge, slug, &pulls, path, key, names, sha)
                })
            },
        )
    };
    let prefix = "new CI job .github/workflows/new.yml:added";
    assert_eq!(
        check(&mut forge).unwrap_err(),
        format!("{prefix}: branch_identity_mismatch")
    );
    forge.run["head_branch"] = "lane/source".into();
    assert_eq!(
        check(&mut forge).unwrap_err(),
        format!("{prefix}: green_job_instances_missing")
    );
    forge.jobs["jobs"][0]["conclusion"] = "success".into();
    assert_eq!(check(&mut forge).unwrap().len(), 1);
}

/// An attempt with one matrix instance missing supplies no proof.
#[test]
fn every_matrix_instance_must_pass_in_the_same_attempt() {
    let sha = "a".repeat(40);
    let row = |id, name, conclusion| {
        serde_json::json!({
            "id":id, "name":name, "run_id":8, "head_sha":sha, "status":"completed", "conclusion":conclusion,
        })
    };
    let names = BTreeSet::from(["job (one)".into(), "job (two)".into()]);
    let first = row(1, "job (one)", "success");
    assert!(green_ids(std::slice::from_ref(&first), &names, 8, &sha).is_none());
    assert!(green_ids(
        &[first.clone(), row(2, "job (two)", "skipped")],
        &names,
        8,
        &sha
    )
    .is_none());
    assert_eq!(
        green_ids(&[first, row(2, "job (two)", "success")], &names, 8, &sha),
        Some(vec![1, 2])
    );
}

/// Only the final active part with the same workflow blob supplies the source identity.
#[test]
fn an_added_job_needs_the_exact_workflow_blob_from_an_active_part() {
    let fixture = Fx::new();
    let repo = fixture.path();
    let base = fixture.base();
    let path = ".github/workflows/new.yml";
    std::fs::create_dir_all(repo.join(".github/workflows")).unwrap();
    let part = fixture.commit(&base, path, "jobs:\n  added:\n    name: Added job\n");
    let other = fixture.commit(&part, "unrelated", "other part");
    let resolver = fixture.commit(
        &part,
        path,
        "jobs:\n  added:\n    name: Added job\n    runs-on: ubuntu-latest\n",
    );
    let result = check_with(
        repo,
        &base,
        &other,
        &[&part, &other],
        |workflow, key, names, head| {
            assert_eq!((workflow, key, head), (path, "added", other.as_str()));
            assert_eq!(*names, BTreeSet::from(["Added job".into()]));
            Ok("proof".into())
        },
    )
    .unwrap();
    assert_eq!(result, ["proof"]);
    let error = check_with(repo, &base, &resolver, &[&part], |_, _, _, _| {
        panic!("forge must not be queried")
    })
    .unwrap_err();
    assert!(error.contains("no_matching_part"), "{error}");
    assert!(check_with(repo, &part, &base, &[], |_, _, _, _| panic!(
        "removal needs no proof"
    ))
    .unwrap()
    .is_empty());
}

struct Forge {
    run: Value,
    jobs: Value,
}

/// Return only the pinned run, preserving a malformed job count for refusal fixtures.
impl Github for Forge {
    fn pages(&mut self, endpoint: &str, field: Option<&str>) -> Result<Vec<Value>, String> {
        assert!(endpoint.starts_with("actions/workflows/new.yml/runs?head_sha="));
        assert!(endpoint.contains("&branch=lane%2Fsource"));
        assert_eq!(field, Some("workflow_runs"));
        Ok(vec![self.run.clone()])
    }

    fn page(&mut self, _: &str, _: Option<&str>) -> Result<Vec<Value>, String> {
        panic!("unexpected first-page query")
    }

    fn log(&mut self, _: u64) -> Result<String, String> {
        panic!("unexpected log query")
    }

    fn rerun(&mut self, _: u64) -> Result<(), String> {
        panic!("unexpected rerun")
    }

    fn value(&mut self, endpoint: &str) -> Result<Value, String> {
        assert_eq!(
            endpoint,
            "actions/runs/8/attempts/2/jobs?per_page=100&page=1"
        );
        Ok(self.jobs.clone())
    }
}

/// A proof includes the exact repository, branch, run, attempt and successful job IDs.
#[test]
fn an_added_job_proof_is_issued_only_for_a_complete_pinned_attempt() {
    let sha = "a".repeat(40);
    let repo = "owner/repo";
    let path = ".github/workflows/new.yml";
    let branch = "lane/source";
    let pulls = [serde_json::json!({"head":{"sha":sha,"ref":branch,"repo":{"full_name":repo}}})];
    let names = BTreeSet::from(["Added job".into()]);
    let mut forge = Forge {
        run: serde_json::json!({
            "id":8, "run_attempt":2, "status":"completed", "head_sha":sha,
            "head_branch":branch, "repository":{"full_name":repo},
            "head_repository":{"full_name":repo}, "path":path, "event":"pull_request",
        }),
        jobs: serde_json::json!({"total_count":1,"jobs":[{
            "id":21,"name":"Added job","run_id":8,"run_attempt":2,"head_sha":sha,"status":"completed","conclusion":"success",
        }]}),
    };
    let check = |forge: &mut Forge| green(forge, repo, &pulls, path, "added", &names, &sha);
    let proof: Value = serde_json::from_str(&check(&mut forge).unwrap()).unwrap();
    assert_eq!(
        proof,
        serde_json::json!({
            "workflow":path,"job_key":"added","head_sha":sha,"head_branch":branch,
            "run_id":8,"run_attempt":2,"job_ids":[21],"conclusion":"success",
        })
    );
    forge.run["head_branch"] = serde_json::json!("lane/other");
    assert_eq!(check(&mut forge).unwrap_err(), "branch_identity_mismatch");
    forge.run["head_branch"] = serde_json::json!(branch);
    forge.jobs["total_count"] = serde_json::json!(2);
    assert_eq!(
        check(&mut forge).unwrap_err(),
        "incomplete attempt job rows"
    );
    forge.jobs["total_count"] = serde_json::json!(1);
    forge.jobs["jobs"][0]["conclusion"] = serde_json::json!("failure");
    assert_eq!(
        check(&mut forge).unwrap_err(),
        "green_job_instances_missing"
    );
}

/// Expand literal matrix axes and refuse inclusion rules that obscure the job identity.
#[test]
fn matrix_job_identity_is_exact_and_rejects_unknown_overrides() {
    let parse = |yaml: &str| Yaml::load_from_str(yaml).unwrap().remove(0);
    let job = parse("name: 'Case (${{ matrix.os }}, ${{ matrix.version }})'\nstrategy:\n  matrix:\n    os: [linux, windows]\n    version: [1, 2]\n");
    assert_eq!(
        matrix::names("case", &job).unwrap(),
        BTreeSet::from([
            "Case (linux, 1)".into(),
            "Case (linux, 2)".into(),
            "Case (windows, 1)".into(),
            "Case (windows, 2)".into(),
        ])
    );
    for override_field in ["include", "exclude"] {
        let job = parse(&format!("name: 'Case (${{{{ matrix.os }}}})'\nstrategy:\n  matrix:\n    os: [linux]\n    {override_field}: []\n"));
        assert_eq!(
            matrix::names("case", &job).unwrap_err(),
            "dynamic_matrix_override"
        );
    }
    let job = parse("name: 'Case (${{ matrix.os }})'\nstrategy:\n  matrix:\n    os: ${{ fromJSON(inputs.os) }}\n");
    assert_eq!(
        matrix::names("case", &job).unwrap_err(),
        "dynamic_matrix_axis"
    );
}

/// Beta checks the reviewed source even when the builder replays it on a new parent.
#[test]
fn beta_checks_new_jobs_on_the_original_reviewed_part() {
    let fixture = Fx::new();
    let repo = fixture.path();
    let base = fixture.base();
    g(repo, &["update-ref", "refs/remotes/origin/main", &base]);
    let path = ".github/workflows/new.yml";
    std::fs::create_dir_all(repo.join(".github/workflows")).unwrap();
    let source = fixture.commit(&base, path, "jobs:\n  added: {}\n");
    let first = fixture.commit(&base, "prefix", "prefix");
    let mut native = crate::land::build_tests::part(2, &source, None);
    native.own_base = Some(base.clone());
    let manifest = crate::land::build::build(&fixture.input(
        vec![crate::land::build_tests::part(1, &first, None), native],
        "",
        None,
    ))
    .unwrap()
    .manifest
    .unwrap();
    assert_ne!(
        g(repo, &["rev-parse", &format!("{}^2", manifest.train_sha)]),
        source
    );
    crate::land::delivery::record(repo, &manifest).unwrap();
    let check_original = |repo: &Path, base: &str, head: &str, sources: &[&str]| {
        check_with(repo, base, head, sources, |job_path, key, _, sha| {
            assert_eq!((job_path, key, sha), (path, "added", source.as_str()));
            Ok("proof".into())
        })
    };
    let proof = with_beta_sources(repo, &manifest.train_sha, check_original).unwrap();
    assert_eq!(proof, ["proof"]);

    g(repo, &["checkout", "main"]);
    g(repo, &["commit", "--allow-empty", "-qm", "Advance main"]);
    let main = g(repo, &["rev-parse", "HEAD"]);
    g(repo, &["update-ref", "refs/remotes/origin/main", &main]);
    g(repo, &["checkout", "--detach", &manifest.train_sha]);
    g(repo, &["merge", "--no-ff", "-m", "Refresh train", &main]);
    let remerged = g(repo, &["rev-parse", "HEAD"]);
    let order = repo.join("train.heads");
    let parents: Vec<_> = manifest
        .parts
        .iter()
        .map(|part| part.merge_head())
        .collect();
    std::fs::write(&order, parents.join("\n")).unwrap();
    let proof = super::super::chain::check_push_chain_with(repo, &remerged, &order, check_original)
        .unwrap();
    assert_eq!(proof, ["proof"]);
}
