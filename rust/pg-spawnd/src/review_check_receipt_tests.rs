use super::review_check_receipt::{observe, selection, Attempt, ExpectedTest};
use serde_json::{json, Value};
use std::{fs, path::Path};

const HEAD: &str = "1111111111111111111111111111111111111111";
const REPORT: &str = r#"<testsuites><testsuite name="fixture::cases"><testcase classname="fixture::cases" name="tests::witness"/></testsuite></testsuites>"#;
const TEST: &str = "tests::witness";

fn expected() -> Value {
    json!({"package":"fixture","binary_id":"fixture::cases","test_name":TEST})
}

fn suite(package: &str, binary: &str, test: &str, ignored: bool) -> Value {
    json!({
        "package-name":package, "binary-id":binary, "status":"listed",
        "testcases":{(test):{"ignored":ignored,"filter-match":{"status":"matches"}}}
    })
}

fn inventory(suites: Value) -> Vec<u8> {
    serde_json::to_vec(&json!({"rust-suites":suites})).unwrap()
}

fn good_inventory() -> Vec<u8> {
    inventory(json!({"fixture::cases":suite("fixture", "fixture::cases", TEST, false)}))
}

fn write_report(path: &Path, report: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, report).unwrap();
}

fn observe_fixture(
    expected: &ExpectedTest,
    report: &Path,
    list: &[u8],
    result: Option<&str>,
    run_ok: bool,
) -> (Result<Value, &'static str>, Vec<bool>) {
    let mut effects = Vec::new();
    let outcome = observe(expected, HEAD, report, |run| {
        effects.push(run);
        if !run {
            return Ok(list.to_vec());
        }
        if let Some(result) = result {
            write_report(report, result);
        }
        if run_ok {
            Ok(Vec::new())
        } else {
            Err("run_failed")
        }
    });
    (outcome, effects)
}

/// A zero exit is insufficient without one runnable inventory row and a matching passing case.
#[test]
fn review_check_receipt_refuses_empty_or_wrong_selection() {
    let target = tempfile::tempdir().unwrap();
    let report = target.path().join("nextest/ci/junit.xml");
    let expected = selection(Some(&expected()), None).unwrap().unwrap();

    let exact = suite("fixture", "fixture::cases", TEST, false);
    for (suites, reason) in [
        (json!({}), "no_match"),
        (
            json!({"other":suite("other", "fixture::cases", TEST, false)}),
            "no_match",
        ),
        (
            json!({"other":suite("fixture", "fixture::other", TEST, false)}),
            "no_match",
        ),
        (
            json!({"other":suite("fixture", "fixture::cases", "witness", false)}),
            "no_match",
        ),
        (json!({"first":exact,"second":exact}), "ambiguous_selection"),
        (
            json!({"ignored":suite("fixture", "fixture::cases", TEST, true)}),
            "ignored_test",
        ),
    ] {
        let (outcome, effects) =
            observe_fixture(&expected, &report, &inventory(suites), Some(REPORT), true);
        assert_eq!(outcome, Err(reason));
        assert_eq!(effects, [false]);
        assert!(!report.exists());
    }
    for (body, passes, reason) in [
        (None, true, "missing_report"),
        (Some("<testsuites>"), true, "invalid_report"),
        (
            Some("<!DOCTYPE testsuites><testsuites/>"),
            true,
            "invalid_report",
        ),
        (Some(REPORT), false, "run_failed"),
        (Some("<testsuites/>"), true, "report_selection_mismatch"),
    ] {
        let (outcome, effects) =
            observe_fixture(&expected, &report, &good_inventory(), body, passes);
        assert_eq!(outcome, Err(reason));
        assert_eq!(effects, [false, true]);
        if report.exists() {
            fs::remove_file(&report).unwrap();
        }
    }
    for body in [
        REPORT.replace("/></testsuite>", "><skipped/></testcase></testsuite>"),
        REPORT.replace("/></testsuite>", "><failure/></testcase></testsuite>"),
        REPORT.replace("/></testsuite>", "><error/></testcase></testsuite>"),
        REPORT.replace(TEST, "tests::other"),
        REPORT.replace("fixture::cases", "fixture::other"),
        REPORT.replace(
            "</testsuite>",
            &format!("<testcase classname=\"fixture::cases\" name=\"{TEST}\"/></testsuite>"),
        ),
    ] {
        let (outcome, _) =
            observe_fixture(&expected, &report, &good_inventory(), Some(&body), true);
        assert_eq!(outcome, Err("report_selection_mismatch"));
        fs::remove_file(&report).unwrap();
    }
}

/// Retry must retain the request and use the current attempt's report.
#[test]
fn review_check_receipt_binds_native_retry_to_head_and_identity() {
    let target = tempfile::tempdir().unwrap();
    let earlier = target.path().join("earlier/nextest/ci/junit.xml");
    let current = target.path().join("current/nextest/ci/junit.xml");
    let tuple = expected();
    let expected = selection(Some(&tuple), Some(&tuple)).unwrap().unwrap();
    assert!(selection(None, None).unwrap().is_none());
    assert_eq!(
        selection(None, Some(&tuple)).unwrap_err(),
        "changed_expectation"
    );
    let mut changed = tuple.clone();
    changed["test_name"] = json!("tests::other");
    assert_eq!(
        selection(Some(&changed), Some(&tuple)).unwrap_err(),
        "changed_expectation"
    );

    write_report(&earlier, REPORT);
    let (outcome, effects) = observe_fixture(&expected, &current, &good_inventory(), None, true);
    assert_eq!(outcome, Err("missing_report"));
    assert_eq!(effects, [false, true]);
    assert_eq!(fs::read_to_string(&earlier).unwrap(), REPORT);

    write_report(&current, REPORT);
    let (outcome, effects) = observe_fixture(&expected, &current, &good_inventory(), None, true);
    assert_eq!(outcome, Err("stale_report"));
    assert!(effects.is_empty());
    assert_eq!(fs::read_to_string(&current).unwrap(), REPORT);
    fs::remove_file(&current).unwrap();

    let (outcome, effects) =
        observe_fixture(&expected, &current, &good_inventory(), Some(REPORT), true);
    assert_eq!(effects, [false, true]);
    let receipt = outcome.unwrap();
    assert_eq!(receipt["head_sha"], HEAD);
    for field in ["package", "binary_id", "test_name"] {
        assert_eq!(receipt[field], tuple[field]);
    }
    assert_eq!(receipt["test_count"], 1);
    for field in ["list_ms", "run_ms"] {
        assert!(receipt[field].is_u64());
    }

    let previous =
        json!({"head_sha":HEAD,"review_expected_test":tuple,"review_check_receipt":receipt});
    let attempt = |requested, head, dry_run| Attempt {
        requested,
        previous: Some(&previous),
        head,
        checkout: None,
        dry_run,
    };
    let refused = attempt(Some(&tuple), Some("another-head"), false)
        .admit()
        .unwrap_err()
        .into_error_data();
    assert_eq!(refused.code.0, -32602);
    assert_eq!(refused.data.unwrap()["type"], "ParameterRefused");
    assert_eq!(
        refused.message,
        "review_check_receipt_refused: changed_head"
    );
    let lost = attempt(None, Some(HEAD), false)
        .admit()
        .unwrap_err()
        .into_error_data();
    assert_eq!(
        lost.message,
        "review_check_receipt_refused: changed_expectation"
    );
    assert!(attempt(Some(&tuple), Some(HEAD), true)
        .admit()
        .unwrap_or_else(|error| panic!("{}", error.into_error_data().message))
        .is_none());
}

/// The initial run refuses a targeted review before any start when it cannot isolate the test.
#[test]
fn review_check_receipt_refuses_unisolated_start() {
    use crate::{cli_review::Dispatch, launch::LaunchSpec, runs::Runs};
    use pg_worker_core::run::{
        record::new_run_id,
        supervise::Config,
        supervisor::{Supervisor, SupervisorCfg},
    };
    use std::sync::Arc;

    let dir = tempfile::tempdir().unwrap();
    let runs = Runs::new(Arc::new(
        Supervisor::new(SupervisorCfg::new(Config {
            state_dir: dir.path().into(),
            ..Config::default()
        }))
        .unwrap(),
    ));
    let request = json!({"card":{"expected_test":expected()}});
    let dispatch = Dispatch {
        head: HEAD.into(),
        binding: None,
        base: None,
    };
    let run_id = new_run_id();
    let refusal = runs
        .start_prepared(
            dir.path(),
            request.as_object().unwrap(),
            "fixture",
            &json!("review"),
            &Value::Null,
            &json!({"harness":"claude"}),
            &run_id,
            "job-fixture",
            LaunchSpec {
                argv: Vec::new(),
                cwd: dir.path().into(),
                env: Default::default(),
                stdin: None,
                prompt: None,
                warnings: None,
                events: None,
                max_request_tokens: None,
                split_inline_diff: false,
            },
            Some(&dispatch),
            &json!({}),
            false,
            None,
        )
        .unwrap_err()
        .into_error_data();
    assert_eq!(refusal.code.0, -32602);
    let data = refusal.data.unwrap();
    assert_eq!(data["type"], "ParameterRefused");
    assert_eq!(data["exit_code"], 2);
    assert_eq!(
        refusal.message,
        "review_check_receipt_refused: missing_isolated_checkout"
    );
    assert!(!dir
        .path()
        .join("runs")
        .join(run_id)
        .join("record.json")
        .exists());
}
