#[cfg(test)]
#[path = "bench_fetch/http.rs"]
mod http;
#[path = "../../test_support/python.rs"]
mod test_python;

include!("bench_fetch/route_coverage.rs");

use rusqlite::Connection;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn fetch(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_plangraph"))
        .arg("bench-fetch")
        .args(args)
        .env_remove("PLANGRAPH_CATALOG_DB")
        .output()
        .unwrap()
}

type Row = (
    String,
    String,
    String,
    String,
    Option<f64>,
    Option<f64>,
    Option<i64>,
);

fn rows(catalog: &Path) -> Vec<Row> {
    let conn = Connection::open(catalog).unwrap();
    let mut statement = conn
        .prepare(
            "SELECT model_id, effort, harness, origin, score, cost_per_task_usd, n_runs
             FROM catalog_benchmark_measurements ORDER BY model_id, effort, harness, origin",
        )
        .unwrap();
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
            ))
        })
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    rows
}

#[test]
fn fixture_fetch_writes_one_row_per_effort_and_own_pass_rates_from_twenty_runs() {
    let tmp = tempfile::tempdir().unwrap();
    let catalog = empty_catalog(tmp.path());
    Connection::open(&catalog)
        .unwrap()
        .execute(
            "INSERT INTO catalog_benchmark_measurements (model_id, harness, origin, score)
             VALUES ('agy/unscored-preview', 'agy', 'aa-index', 15.0)",
            [],
        )
        .unwrap();
    let config = tmp.path().join("bench.toml");
    std::fs::write(
        &config,
        r#"
source_url = "https://example.invalid/api/v2/language/models"
index_version = "aa-test"

[[cell]]
model = "omniroute/cx-demo"
harness = "codex"
efforts = ["low", "high"]
slug = "demo-{effort}"

[[cell]]
model = "flat"
harness = "agy"

[[cell]]
model = "opencode/absent"
harness = "opencode"
slug = "absent-model"

[[cell]]
model = "unscored-preview"
harness = "agy"
"#,
    )
    .unwrap();
    // A recorded response in the Artificial Analysis v2 models shape.
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/aa-models.json");
    // 20 finished runs on one cell (15 ok) and 19 on another: only the first reaches the floor.
    let now = chrono::Utc::now();
    let attempts: Vec<Value> = (0..39)
        .map(|i| {
            let (model, harness, effort) = if i < 20 {
                ("omniroute/cx-demo", "codex", "high")
            } else {
                ("flat", "agy", "")
            };
            json!({
                "attempt_id": format!("run-{i}"), "role": "implement", "leg": "x",
                "requested_model": model, "harness": harness,
                "effort": if effort.is_empty() { Value::Null } else { json!(effort) },
                "started_at": (now - chrono::Duration::hours(1)).to_rfc3339(),
                "exit_class": if !(15..20).contains(&i) { "ok" } else { "check_fail" },
                "cost": if i < 20 { json!(0.5) } else { Value::Null }
            })
        })
        .collect();
    let attempts_file = tmp.path().join("attempts.json");
    std::fs::write(&attempts_file, Value::Array(attempts).to_string()).unwrap();

    let output = fetch(&[
        "--config",
        config.to_str().unwrap(),
        "--source",
        source.to_str().unwrap(),
        "--catalog",
        catalog.to_str().unwrap(),
        "--attempts",
        attempts_file.to_str().unwrap(),
    ]);
    // The unmatched slug is reported and makes the run fail after the matched rows are stored.
    assert_eq!(
        output.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["source_models_stored"], 5);
    assert_eq!(report["tier"], "free");
    assert_eq!(report["index_version"], "5");
    assert_eq!(report["source_models_with_intelligence"], 4);
    assert_eq!(report["source_models_with_price"], 4);
    assert_eq!(
        report["rows_written"], 3,
        "unscored cells keep prior measurements"
    );
    assert_eq!(report["own_rows_written"], 1);
    assert_eq!(report["own_below_floor"], 1);
    assert_eq!(report["cost_unknown"], 1);
    assert_eq!(
        report["unscored"],
        json!([{"model": "agy/unscored-preview", "effort": "", "harness": "agy",
                "slug": "unscored-preview"}])
    );
    assert_eq!(
        report["unmatched"],
        json!([{"model": "opencode/absent", "effort": "", "harness": "opencode",
                "slug": "absent-model"}])
    );
    let s = String::from;
    assert_eq!(
        rows(&catalog),
        vec![
            (
                s("agy/flat"),
                s(""),
                s("agy"),
                s("aa-index"),
                Some(38.0),
                Some(0.05),
                None
            ),
            (
                s("agy/unscored-preview"),
                s(""),
                s("agy"),
                s("aa-index"),
                Some(15.0),
                None,
                None
            ),
            (
                s("omniroute/cx-demo"),
                s("high"),
                s("codex"),
                s("aa-index"),
                Some(52.5),
                None,
                None
            ),
            (
                s("omniroute/cx-demo"),
                s("high"),
                s("codex"),
                s("own"),
                Some(75.0),
                Some(0.5),
                Some(20)
            ),
            (
                s("omniroute/cx-demo"),
                s("low"),
                s("codex"),
                s("aa-index"),
                Some(41.0),
                Some(0.2),
                None
            ),
        ]
    );
    // The view the route reads prefers the own row and keeps the row fresh.
    let conn = Connection::open(&catalog).unwrap();
    let (origin, stale): (String, i64) = conn
        .query_row(
            "SELECT origin, stale FROM catalog_benchmark_rows
             WHERE model_id = 'omniroute/cx-demo' AND effort = 'high'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!((origin.as_str(), stale), ("own", 0));
    let record: String = conn
        .query_row(
            "SELECT source_record FROM catalog_benchmark_measurements
             WHERE model_id = 'agy/flat' AND origin = 'aa-index'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let record: Value = serde_json::from_str(&record).unwrap();
    assert_eq!(record["slug"], "flat");
    assert_eq!(record["tok_per_s"], 210.0);

    // Every listed model and effort variant is stored, routed or not, with every field.
    let stored: i64 = conn
        .query_row("SELECT count(*) FROM benchmark_source_models", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(stored, 5);
    type Source = (
        String,
        String,
        String,
        String,
        Option<f64>,
        Option<f64>,
        f64,
        f64,
        String,
    );
    let unrouted: Source = conn
        .query_row(
            "SELECT base_slug, effort, creator, release_date, coding_index, math_index,
                    price_1m_output, ttft_seconds, evaluations
             FROM benchmark_source_models WHERE slug = 'unrouted-model-xhigh'",
            [],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                ))
            },
        )
        .unwrap();
    assert_eq!(
        (
            &unrouted.0[..],
            &unrouted.1[..],
            &unrouted.2[..],
            &unrouted.3[..]
        ),
        ("unrouted-model", "xhigh", "Other Lab", "2026-12-01")
    );
    assert_eq!(
        (unrouted.4, unrouted.5, unrouted.6, unrouted.7),
        (Some(57.0), Some(90.0), 21.0, 12.0)
    );
    assert_eq!(
        serde_json::from_str::<Value>(&unrouted.8).unwrap()["gpqa"],
        0.88
    );
    let (index, release): (Option<f64>, Option<String>) = conn
        .query_row(
            "SELECT intelligence_index, release_date FROM benchmark_source_models
             WHERE slug = 'unscored-preview'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((index, release), (None, None));
    let record: String = conn
        .query_row(
            "SELECT record FROM benchmark_source_models WHERE slug = 'demo-low'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&record).unwrap()["evaluations"]["tau2"],
        0.6
    );
    let original: Value = serde_json::from_str(&std::fs::read_to_string(source).unwrap()).unwrap();
    for model in original["data"].as_array().unwrap() {
        let stored: String = conn
            .query_row(
                "SELECT record FROM benchmark_source_models WHERE slug = ?1",
                [model["slug"].as_str().unwrap()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(serde_json::from_str::<Value>(&stored).unwrap(), *model);
    }
}

#[test]
fn fetch_refuses_a_catalog_without_the_route_tables_and_never_creates_one() {
    let tmp = tempfile::tempdir().unwrap();
    let bare = tmp.path().join("bare.db");
    Connection::open(&bare)
        .unwrap()
        .execute_batch("CREATE TABLE other (x)")
        .unwrap();
    let missing = tmp.path().join("missing.db");
    let source = tmp.path().join("source.json");
    std::fs::write(&source, r#"{"data": []}"#).unwrap();
    let config = repo().join("rust/plangraph-cli/benchmark_legs.toml");
    for catalog in [&bare, &missing] {
        let output = fetch(&[
            "--config",
            config.to_str().unwrap(),
            "--source",
            source.to_str().unwrap(),
            "--catalog",
            catalog.to_str().unwrap(),
            "--no-own",
        ]);
        assert_eq!(output.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&output.stderr).contains("catalog"));
    }
    assert!(!missing.exists());
}

#[test]
fn live_fetch_without_a_private_key_fails_with_one_line_naming_the_key_file() {
    let tmp = tempfile::tempdir().unwrap();
    let catalog = empty_catalog(tmp.path());
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_plangraph"))
            .args(["bench-fetch", "--no-own", "--catalog"])
            .arg(&catalog)
            .arg("--config")
            .arg(repo().join("rust/plangraph-cli/benchmark_legs.toml"))
            .env_remove("ARTIFICIALANALYSIS_API_KEY")
            .env("HOME", tmp.path())
            .env("USERPROFILE", tmp.path())
            .env("PLANGRAPH_ENV_FILE", tmp.path().join("absent.env"))
            .output()
            .unwrap()
    };
    let output = run();
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
    assert!(
        stderr.contains("~/.config/plangraph/artificialanalysis.key"),
        "{stderr}"
    );
    #[cfg(unix)]
    {
        // A key file others can read is refused before it is read or sent.
        use std::os::unix::fs::PermissionsExt;
        let file = tmp.path().join(".config/plangraph/artificialanalysis.key");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "secret-test-value").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        let output = run();
        assert_eq!(output.status.code(), Some(2));
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("mode 0600"), "{stderr}");
        assert!(!stderr.contains("secret-test-value"));
    }
}
