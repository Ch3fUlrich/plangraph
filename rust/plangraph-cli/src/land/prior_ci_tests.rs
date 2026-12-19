use super::*;
use serde_json::json;

/// A full page of ignored outcomes cannot hide an older unresolved failure.
#[test]
fn prior_ci_scans_past_an_entire_page_of_cancelled_runs() {
    struct Forge;
    impl Github for Forge {
        fn pages(&mut self, endpoint: &str, field: Option<&str>) -> Result<Vec<Value>, String> {
            let mut runs = self.page(endpoint, field)?;
            let mut red = runs[0].clone();
            red["id"] = 6.into();
            red["conclusion"] = "failure".into();
            runs.push(red);
            Ok(runs)
        }
        fn page(&mut self, _: &str, _: Option<&str>) -> Result<Vec<Value>, String> {
            Ok(vec![
                json!({"id":7,"run_attempt":1,"head_sha":"c".repeat(40),
                "head_branch":"land/train-fixture","head_repository":{"full_name":"fixture/example"},
                "event":"pull_request","display_title":"Tests: fixture","conclusion":"cancelled"});
                100
            ])
        }
        fn value(&mut self, endpoint: &str) -> Result<Value, String> {
            assert_eq!(
                endpoint,
                "actions/runs/6/attempts/1/jobs?per_page=100&page=1"
            );
            Ok(
                json!({"total_count":1,"jobs":[{"id":80,"run_id":6,"run_attempt":1,"conclusion":"failure"}]}),
            )
        }
        fn log(&mut self, _: u64) -> Result<String, String> {
            unreachable!()
        }
        fn rerun(&mut self, _: u64) -> Result<(), String> {
            unreachable!()
        }
    }
    let (receipt, _) = latest(
        &mut Forge,
        "fixture/example",
        "land/train-fixture",
        &"a".repeat(40),
    )
    .unwrap()
    .expect("older red run");
    assert_eq!(receipt.run, 6);
    assert_eq!(receipt.jobs, [80]);
}

/// A passing replay for one candidate cannot admit its sibling or a later attempt.
#[test]
fn fast_checks_require_an_exact_head_receipt_for_the_prior_red() {
    let expected = Receipt {
        branch: "beta".into(),
        head: "a".repeat(40),
        failed_head: "c".repeat(40),
        run: 10,
        attempt: 1,
        jobs: vec![55],
    };
    let mut stale = expected.clone();
    stale.head = "b".repeat(40);
    assert!(require_receipt(&expected, Some(&expected)).is_ok());
    assert!(require_receipt(&expected, Some(&stale)).is_err());
    assert!(require_receipt(&expected, None).is_err());
    stale = expected.clone();
    stale.attempt += 1;
    assert!(require_receipt(&expected, Some(&stale)).is_err());
}

/// Cargo's failure trailer binds a libtest case to its package and integration target.
#[test]
fn fast_checks_prior_red_parses_exact_libtest_target() {
    replay::assert_libtest_replay();
}

/// Failed Windows compile steps carry their original Cargo argv for native execution.
#[test]
fn fast_checks_prior_red_selects_the_failed_windows_step() {
    replay::assert_windows_step();
}

/// An interrupted rerun leaves the previous actionable attempt in force.
#[test]
fn prior_ci_replays_failure_before_interrupted_rerun() {
    struct Forge {
        row: Value,
        failed_jobs: Value,
    }
    impl Github for Forge {
        fn pages(&mut self, endpoint: &str, _: Option<&str>) -> Result<Vec<Value>, String> {
            assert!(!endpoint.contains("status=completed"), "{endpoint}");
            let mut green = self.row.clone();
            green["id"] = json!(9);
            green["run_attempt"] = json!(1);
            green["conclusion"] = json!("success");
            Ok(vec![self.row.clone(), green])
        }
        fn page(&mut self, _: &str, _: Option<&str>) -> Result<Vec<Value>, String> {
            unreachable!()
        }
        fn value(&mut self, endpoint: &str) -> Result<Value, String> {
            match endpoint {
                "actions/runs/10/attempts/1" => {
                    let mut previous = self.row.clone();
                    previous["run_attempt"] = json!(1);
                    previous["status"] = json!("completed");
                    previous["conclusion"] = json!("failure");
                    Ok(previous)
                }
                "actions/runs/10/attempts/1/jobs?per_page=100&page=1" => {
                    Ok(self.failed_jobs.clone())
                }
                _ => panic!("unexpected request {endpoint}"),
            }
        }
        fn log(&mut self, _: u64) -> Result<String, String> {
            unreachable!()
        }
        fn rerun(&mut self, _: u64) -> Result<(), String> {
            unreachable!()
        }
    }
    let branch = "land/train-fixture";
    let mut forge = Forge {
        row: json!({"id":10,"run_attempt":2,"head_sha":"c".repeat(40),
            "head_branch":branch,"head_repository":{"full_name":"fixture/example"},
            "event":"pull_request","display_title":"Tests: fixture"}),
        failed_jobs: json!({"total_count":1,
            "jobs":[{"id":80,"run_id":10,"run_attempt":1,"conclusion":"failure"}]}),
    };
    for (status, conclusion) in [
        ("completed", json!("cancelled")),
        ("in_progress", Value::Null),
    ] {
        forge.row["status"] = json!(status);
        forge.row["conclusion"] = conclusion;
        let (receipt, _) = latest(&mut forge, "fixture/example", branch, &"a".repeat(40))
            .unwrap()
            .unwrap();
        assert_eq!(
            (receipt.run, receipt.attempt, receipt.jobs),
            (10, 1, vec![80])
        );
    }
    forge.row["run_attempt"] = json!(1);
    forge.row["status"] = json!("completed");
    forge.row["conclusion"] = json!("startup_failure");
    forge.failed_jobs = json!({"total_count":0, "jobs":[]});
    let (receipt, _) = latest(&mut forge, "fixture/example", branch, &"a".repeat(40))
        .unwrap()
        .unwrap();
    assert_eq!((receipt.run, receipt.attempt), (10, 1));
    assert!(receipt.jobs.is_empty());
    assert!(require_receipt(&receipt, None).is_err());
    assert!(require_receipt(&receipt, Some(&receipt)).is_ok());
}
