use super::*;
use crate::ci_watch::{keeper, watch_scan, Task};
use std::collections::BTreeMap;
use std::io::{Cursor, Write};

const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const REPO: &str = "example/plangraph";
const TEST: &str = "tests/test_sample.py::test_retry[param with spaces]";
const RUNNER: &str = "fixture-runner";

struct Actions {
    run: Value,
    artifacts: Vec<Value>,
    job: Value,
    job_log: String,
    archive: Vec<u8>,
    downloads: usize,
}

impl Actions {
    fn sqlite(
        run_id: u64,
        attempt: u64,
        artifact_attempt: u64,
        verdict: &str,
        retry_log: &str,
    ) -> Self {
        let suite = "sqlite";
        let job_log = format!("FAILED {TEST}@group - first failure\n");
        let archive = zip_bundles(&[(
            "",
            report(run_id, artifact_attempt, suite, TEST, verdict),
            &job_log,
            retry_log,
        )]);
        Self::new(
            run_id,
            attempt,
            &format!("flake-sqlite-1-{artifact_attempt}"),
            "Python tests, SQLite keeper (shard 1 of 3)",
            job_log,
            archive,
        )
    }

    fn new(
        run_id: u64,
        attempt: u64,
        name: &str,
        job: &str,
        job_log: String,
        archive: Vec<u8>,
    ) -> Self {
        Self {
            run: json!({"id":run_id,"head_sha":SHA,"head_branch":"main","event":"push",
                "status":"completed","conclusion":"failure","run_attempt":attempt}),
            artifacts: vec![json!({"id":500,"name":name,"size_in_bytes":archive.len(),
                "expired":false,"created_at":"2026-02-01T10:05:00Z","workflow_run":{"id":run_id,"head_sha":SHA}})],
            job: json!({"id":100,"run_id":run_id,"head_sha":SHA,"runner_name":RUNNER,
                "name":job,"conclusion":"failure",
                "started_at":"2026-02-01T10:00:00Z","completed_at":"2026-02-01T10:06:00Z"}),
            job_log,
            archive,
            downloads: 0,
        }
    }
}

impl Github for Actions {
    fn pages(&mut self, endpoint: &str, field: Option<&str>) -> Result<Vec<Value>> {
        if endpoint == "pulls?state=open&per_page=100" {
            return Ok(vec![]);
        }
        let run = self.run["id"].as_u64().unwrap();
        let attempt = self.run["run_attempt"].as_u64().unwrap();
        assert!(
            endpoint == format!("actions/runs/{run}/jobs?filter=latest&per_page=100")
                || endpoint == format!("actions/runs/{run}/attempts/{attempt}/jobs?per_page=100"),
            "{endpoint}"
        );
        assert_eq!(field, Some("jobs"));
        Ok(vec![self.job.clone()])
    }

    fn page(&mut self, endpoint: &str, field: Option<&str>) -> Result<Vec<Value>> {
        assert!(endpoint.starts_with("actions/workflows/tests.yml/runs?"));
        assert_eq!(field, Some("workflow_runs"));
        Ok(vec![self.run.clone()])
    }

    fn log(&mut self, job: u64) -> Result<String> {
        assert_eq!(job, 100);
        Ok(self.job_log.clone())
    }

    fn flake_artifacts(&mut self, run: u64) -> Result<Vec<Value>> {
        assert_eq!(self.run["id"], run);
        Ok(self.artifacts.clone())
    }

    fn flake_archive(&mut self, id: u64) -> Result<Vec<u8>> {
        assert_eq!(id, 500);
        self.downloads += 1;
        Ok(self.archive.clone())
    }

    fn rerun(&mut self, _: u64) -> Result<()> {
        panic!("same-SHA artifact classification must not request a rerun");
    }
}

fn report(run: u64, attempt: u64, suite: &str, test: &str, verdict: &str) -> Value {
    let passing = verdict == "fail-pass";
    let items = if passing {
        vec![
            json!({"key":producer::key(suite, test),"project":"plangraph",
            "under":"plangraph:WRONG","title":"artifact text must stay local","priority":0}),
        ]
    } else {
        vec![]
    };
    json!({
        "suite":suite,"runner":RUNNER,"run_id":run.to_string(),"attempt":attempt.to_string(),
        "sha":SHA,"result":"red","verdict":verdict,
        "first_log":format!("/runner/temp/flake-{suite}/first.log"),
        "second_log":format!("/runner/temp/flake-{suite}/second.log"),
        "tests":[{"id":test,"first":"failed","second":if passing {"passed"} else {"failed"},"flaky":passing}],
        "keeper_items":items
    })
}

fn zip_bundles(bundles: &[(&str, Value, &str, &str)]) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (prefix, report, first, second) in bundles {
        let items = json!({"items":report["keeper_items"]});
        for (name, value) in [
            ("flake-record.json", report.to_string()),
            ("flake-items.json", items.to_string()),
            ("first.log", first.to_string()),
            ("second.log", second.to_string()),
        ] {
            zip.start_file(format!("{prefix}{name}"), options).unwrap();
            zip.write_all(value.as_bytes()).unwrap();
        }
    }
    zip.finish().unwrap().into_inner()
}

#[derive(Default)]
struct Keeper {
    items: Vec<Value>,
    lookups: usize,
    lose_create_reply: bool,
}

impl keeper::Keeper for Keeper {
    fn show(&mut self, key: &str) -> Result<Option<Value>> {
        self.lookups += 1;
        if key == "plangraph:LESSONS-ENFORCE" {
            return Ok(Some(json!({"state":"open"})));
        }
        let id = key.strip_prefix("plangraph:").unwrap();
        Ok(self
            .items
            .iter()
            .any(|item| item["id"] == id)
            .then(|| json!({"state":"done"})))
    }

    fn create(&mut self, item: Value) -> Result<()> {
        self.items.push(item);
        if std::mem::take(&mut self.lose_create_reply) {
            return Err("fixture lost the create response".into());
        }
        Ok(())
    }
}

fn watch(
    dir: &Path,
    gh: &mut Actions,
    keeper: &mut Keeper,
    with_keeper: bool,
) -> (Vec<String>, Vec<Task>) {
    let mut tasks = Vec::new();
    let rows = watch_scan(
        gh,
        REPO,
        dir,
        &BTreeMap::new(),
        false,
        |task| {
            tasks.push(task.clone());
            Ok(true)
        },
        |_| Ok(false),
        |_, _| panic!("unexpected Keeper cancel"),
        |evidence| {
            if with_keeper {
                keeper::ensure_flake(keeper, evidence)?;
            }
            Ok(with_keeper)
        },
    )
    .unwrap();
    (rows, tasks)
}

#[test]
fn creates_one_lesson_and_records_each_later_sighting_once_across_invocations() {
    let dir = tempfile::tempdir().unwrap();
    let retry = format!("PASSED {TEST}\nretry exit status: 0\n");
    let mut keeper = Keeper::default();
    let mut actions = Actions::sqlite(77, 1, 1, "fail-pass", &retry);
    let (rows, tasks) = watch(dir.path(), &mut actions, &mut keeper, true);
    assert!(tasks.is_empty());
    assert_eq!(keeper.items.len(), 1);
    let item = &keeper.items[0];
    assert_eq!(item["id"], producer::key("sqlite", TEST));
    assert_eq!(item["project"], "plangraph");
    assert_eq!(item["under"], "plangraph:LESSONS-ENFORCE");
    assert_eq!(item["priority"], 10);
    assert_ne!(item["title"], "artifact text must stay local");
    let description = item["description"].as_str().unwrap();
    for needle in [
        RUNNER,
        "run 77 attempt 1",
        SHA,
        "first.log",
        "second.log",
        "/artifacts/500",
    ] {
        assert!(description.contains(needle), "{description}");
    }
    assert!(rows.iter().any(|row| row.contains("red run 77")));

    watch(dir.path(), &mut actions, &mut keeper, true);
    assert_eq!(actions.downloads, 1, "verified archive downloaded again");
    actions.artifacts.clear();
    let (_, tasks) = watch(dir.path(), &mut actions, &mut keeper, true);
    assert!(tasks.is_empty(), "expired artifact produced a new fix task");
    let mut next = Actions::sqlite(77, 2, 2, "fail-pass", &retry);
    watch(dir.path(), &mut next, &mut keeper, true);
    watch(dir.path(), &mut next, &mut keeper, true);
    assert_eq!(keeper.items.len(), 1);
    let recurrences = std::fs::read_to_string(dir.path().join("recurrences.jsonl")).unwrap();
    let rows: Vec<Value> = recurrences
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["attempt"], 2);
    assert_eq!(rows[0]["sha"], SHA);
    assert_eq!(
        rows[0]["key"],
        format!("plangraph:{}", producer::key("sqlite", TEST))
    );
}

#[test]
fn fail_fail_stale_and_forged_records_keep_the_ordinary_red_path() {
    let passing = format!("PASSED {TEST}\n");
    let failed = format!("PASSED {TEST}\nERROR {TEST} - teardown\n");
    let mut cases = [
        Actions::sqlite(77, 1, 1, "fail-fail", &failed),
        Actions::sqlite(77, 1, 1, "fail-pass", &failed),
        Actions::sqlite(77, 2, 1, "fail-pass", &passing),
        Actions::sqlite(77, 1, 1, "fail-pass", &passing),
        Actions::sqlite(77, 1, 1, "fail-pass", &passing),
        Actions::sqlite(77, 1, 1, "fail-pass", &passing),
        Actions::sqlite(77, 1, 1, "fail-pass", &passing),
        Actions::sqlite(77, 2, 2, "fail-pass", &passing),
    ];
    cases[3].artifacts[0]["workflow_run"]["head_sha"] = json!("b".repeat(40));
    let mut forged = report(77, 1, "sqlite", TEST, "fail-pass");
    forged["runner"] = json!("other-runner");
    cases[4].archive = zip_bundles(&[("", forged, &cases[4].job_log, &passing)]);
    let mut foreign_item = report(77, 1, "sqlite", TEST, "fail-pass");
    foreign_item["keeper_items"][0]["project"] = json!("another-project");
    cases[5].archive = zip_bundles(&[("", foreign_item, &cases[5].job_log, &passing)]);
    let valid = report(77, 1, "sqlite", TEST, "fail-pass");
    cases[6].archive = zip_bundles(&[("../", valid, &cases[6].job_log, &passing)]);
    cases[7].artifacts[0]["created_at"] = json!("2026-02-01T09:59:59Z");
    for mut actions in cases {
        let dir = tempfile::tempdir().unwrap();
        let mut keeper = Keeper::default();
        let (_, tasks) = watch(dir.path(), &mut actions, &mut keeper, true);
        assert!(keeper.items.is_empty());
        assert_eq!(tasks.len(), 1);
        assert!(!dir.path().join(STATE).exists());
    }
}

#[test]
fn pending_delivery_survives_run_advancement_and_a_lost_keeper_response() {
    let dir = tempfile::tempdir().unwrap();
    let retry = format!("PASSED {TEST}\n");
    let mut keeper = Keeper {
        lose_create_reply: true,
        ..Keeper::default()
    };
    watch(
        dir.path(),
        &mut Actions::sqlite(77, 1, 1, "fail-pass", &retry),
        &mut keeper,
        false,
    );
    assert_eq!(keeper.lookups, 0);
    let mut green = Actions::sqlite(78, 1, 1, "fail-pass", &retry);
    green.run["conclusion"] = json!("success");
    let (rows, _) = watch(dir.path(), &mut green, &mut keeper, true);
    assert!(rows
        .iter()
        .any(|row| row.starts_with("keeper delivery pending:")));
    watch(dir.path(), &mut green, &mut keeper, true);
    assert_eq!(keeper.items.len(), 1);
    assert_eq!(green.downloads, 0);
}

#[test]
fn windows_artifact_can_carry_two_suites_without_masking_another_red_test() {
    let dir = tempfile::tempdir().unwrap();
    let first = "test sample::retry ... FAILED\n";
    let second = "test sample::retry ... ok\n";
    let windows = zip_bundles(&[
        (
            "flake-windows-spawnd/",
            report(77, 1, "windows-spawnd", "sample::retry", "fail-pass"),
            first,
            second,
        ),
        (
            "flake-windows-worker-core/",
            report(77, 1, "windows-worker-core", "sample::retry", "fail-pass"),
            first,
            second,
        ),
    ]);
    let mut actions = Actions::new(
        77,
        1,
        "flake-windows-1",
        "Rust spawner and worker core tests on Windows",
        format!("{first}test sample::persistent ... FAILED\n"),
        windows,
    );
    let mut keeper = Keeper::default();
    let (_, tasks) = watch(dir.path(), &mut actions, &mut keeper, true);
    assert_eq!(keeper.items.len(), 2);
    assert_ne!(keeper.items[0]["id"], keeper.items[1]["id"]);
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].test, "sample::persistent");
}
