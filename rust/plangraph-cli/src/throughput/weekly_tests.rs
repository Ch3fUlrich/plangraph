use super::*;
use crate::ci_watch::github::Github;
use std::{fs, path::PathBuf};

struct Fixture;

impl Transport for Fixture {
    fn call(&self, verb: &str, body: Option<Value>) -> Result<Value, String> {
        assert_eq!(verb, "land");
        let body = body.unwrap();
        let monday = 1_767_571_200_000_i64;
        match body["action"].as_str() {
            Some("stage_day") if body["start"] == monday => Ok(json!({"stages": [
                {"batch_key":"train-a","stage":"merge","ended_at_ms":monday + 120_000},
            ]})),
            Some("stage_day") => Ok(json!({"stages":[]})),
            Some("timeline") => {
                Ok(json!({"train":{"merge":"abc"}, "accepts":[monday, monday + 60_000]}))
            }
            _ => panic!("unexpected Keeper operation {body}"),
        }
    }
}

impl Github for Fixture {
    fn pages(&mut self, endpoint: &str, _field: Option<&str>) -> Result<Vec<Value>, String> {
        if endpoint.starts_with("actions/workflows") {
            if !endpoint.contains("created=2026-01-05") {
                return Ok(vec![]);
            }
            return Ok((1..=2).map(|id| json!({
                "id": id, "head_branch": format!("batch/train-{id}"), "run_attempt": 1,
                "status": "completed", "conclusion": if id == 1 { "success" } else { "failure" },
                "created_at": "2026-01-05T00:01:00Z",
            })).collect());
        }
        let result = if endpoint.starts_with("actions/runs/1/") {
            "success"
        } else {
            "failure"
        };
        Ok(vec![json!({"name":"ci-gate", "conclusion":result,
            "started_at":"2026-01-05T00:01:01Z", "completed_at":"2026-01-05T00:02:02Z"})])
    }

    fn page(&mut self, _: &str, _: Option<&str>) -> Result<Vec<Value>, String> {
        unreachable!()
    }
    fn log(&mut self, _: u64) -> Result<String, String> {
        unreachable!()
    }
    fn rerun(&mut self, _: u64) -> Result<(), String> {
        unreachable!()
    }
}

#[test]
fn fixture_computes_each_metric_and_stores_the_same_report_twice() {
    let temp = tempfile::tempdir().unwrap();
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(
        "CREATE TABLE throughput_hourly(repo,bucket,through);
        CREATE TABLE throughput_item_landing(repo,item,landed);",
    )
    .unwrap();
    let start = NaiveDate::from_ymd_opt(2026, 1, 5).unwrap();
    let end = start + Days::new(7);
    let from = midnight(start);
    let repo = "example/demo";
    for hour in (from..midnight(end)).step_by(3600) {
        db.execute(
            "INSERT INTO throughput_hourly VALUES (?1,?2,?3)",
            params![repo, hour, hour + 3600],
        )
        .unwrap();
    }
    for (id, at) in [("A", from), ("B", from + 1), ("outside", midnight(end))] {
        db.execute(
            "INSERT INTO throughput_item_landing VALUES (?1,?2,?3)",
            params![repo, id, at],
        )
        .unwrap();
    }
    let runs = temp.path().join("runs");
    for (id, role) in [("writer", "implement"), ("reader", "review")] {
        let dir = runs.join(id);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("record.json"),
            json!({
                "run_id": id, "role": role, "pid": 1, "item_key": "demo:A", "started": from,
            })
            .to_string(),
        )
        .unwrap();
    }
    let turns =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/operator_turns/valid");
    let env = Env::from([
        (
            "PLANGRAPH_WEEKLY_OPERATOR_DATA".into(),
            turns.to_string_lossy().into(),
        ),
        (
            "PLANGRAPH_THROUGHPUT_RUNS".into(),
            runs.to_string_lossy().into(),
        ),
        ("PLANGRAPH_WEEKLY_KEEPER_PROJECT".into(), "demo".into()),
        ("PLANGRAPH_WEEKLY_MONTHLY_USD".into(), "31".into()),
        ("PLANGRAPH_WEEKLY_CI_USD_PER_MINUTE".into(), "0.5".into()),
    ]);
    let out = report(&db, &env, &Fixture, &mut Fixture, repo, start, end).unwrap();
    let metrics = &out["metrics"];
    for (name, expected) in [
        ("cost_per_landed_item", 4.5),
        ("operator_turns_per_landed_item", 1.5),
        ("review_seat_share", 0.5),
        ("time_to_merge", 60.0),
        ("green_train_share", 0.5),
    ] {
        assert_eq!(metrics[name]["value"], expected, "{name}");
        assert!(metrics[name]["query"]
            .as_str()
            .is_some_and(|query| !query.is_empty()));
    }
    let evidence = temp.path().join("evidence");
    publish(&db, &evidence, repo, end, &out).unwrap();
    publish(&db, &evidence, repo, end, &out).unwrap();
    let saved = db
        .query_row("SELECT report FROM weekly_five_numbers", [], |r| {
            r.get::<_, String>(0)
        })
        .unwrap();
    let file = fs::read_to_string(evidence.join("example/demo/2026-01-12.json")).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&saved).unwrap(), out);
    assert_eq!(serde_json::from_str::<Value>(&file).unwrap(), out);
}
