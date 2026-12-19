use std::collections::BTreeSet;

/// The default and xhigh cells select distinct score and cost rows.
#[test]
fn muse_spark_cells_match_their_benchmark_efforts() {
    let config = repo().join("rust/plangraph-cli/benchmark_legs.toml");
    let cells = fetch(&["--config", config.to_str().unwrap(), "--cells"]);
    assert!(cells.status.success(), "{cells:?}");
    let cells: Vec<Value> = serde_json::from_slice(&cells.stdout).unwrap();
    let slug = |effort| {
        cells
            .iter()
            .find(|cell| {
                cell["model"] == "opencode-go/muse-spark-1.3-contributor"
                    && cell["effort"] == effort
            })
            .unwrap()["slug"]
            .as_str()
            .unwrap()
    };
    assert_eq!(slug(""), "muse-spark-1-3-contributor");
    assert_eq!(slug("xhigh"), "muse-spark-1-3-xhigh");
}

/// A catalog with the schema the route reads, without any seeded rows.
fn empty_catalog(dir: &Path) -> PathBuf {
    let path = dir.join("catalog.db");
    let schema =
        std::fs::read_to_string(repo().join("src/plangraph/routing_support/catalog_schema.sql"))
            .unwrap();
    Connection::open(&path)
        .unwrap()
        .execute_batch(&schema)
        .unwrap();
    path
}

/// Build a scored model with V2 cost and performance fields.
fn entry(slug: &str, score: Value, cost: Value) -> Value {
    json!({
        "slug": slug,
        "evaluations": {"artificial_analysis_intelligence_index": score},
        "pricing": {"price_1m_input_tokens": 1.5},
        "performance_v3": {"mean_output_tokens_per_second": 120.0,
                           "mean_time_to_first_token_seconds": 2.5},
        "artificial_analysis_intelligence_index_cost": {"cost_per_task": {"total_cost": cost}}
    })
}

/// Every leg the route may rank gets u_core once the configured cells are fetched: a leg added to
/// the route without a cell in rust/plangraph-cli/benchmark_legs.toml fails here.
#[test]
fn every_route_candidate_has_a_benchmark_row_after_a_fixture_fetch() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("catalog.sqlite");
    let seeded = test_python::command()
        .current_dir(repo())
        .args(["-m", "plangraph.routing_support.catalog_db", "--db-path"])
        .arg(&db)
        .arg("init-and-seed")
        .output()
        .unwrap();
    assert!(
        seeded.status.success(),
        "{}",
        String::from_utf8_lossy(&seeded.stderr)
    );
    let config_path = repo().join("rust/plangraph-cli/benchmark_legs.toml");
    // One source entry per distinct slug, shared by cells that use the same source model.
    let cells = fetch(&["--config", config_path.to_str().unwrap(), "--cells"]);
    assert_eq!(cells.status.code(), Some(0));
    let cells: Vec<Value> = serde_json::from_slice(&cells.stdout).unwrap();
    let data: Vec<Value> = cells
        .iter()
        .map(|cell| cell["slug"].as_str().unwrap())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|slug| entry(slug, json!(53.125), json!(0.547)))
        .collect();
    let source = tmp.path().join("source.json");
    let snapshot = json!({"tier": "free", "intelligence_index_version": 5, "data": data});
    std::fs::write(&source, snapshot.to_string()).unwrap();
    let output = fetch(&[
        "--config",
        config_path.to_str().unwrap(),
        "--source",
        source.to_str().unwrap(),
        "--catalog",
        db.to_str().unwrap(),
        "--no-own",
    ]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let state = tmp.path().join("state");
    let mut missing = vec![];
    let mut seen = 0;
    for (role, extra) in [
        ("implement", vec![]),
        ("research", vec![]),
        ("orchestrate", vec![]),
        ("review", vec!["--exclude-family", "openai"]),
    ] {
        let output = test_python::command()
            .current_dir(repo())
            .env("PLANGRAPH_OWN_HARNESS", "off")
            .env("PLANGRAPH_OMNIROUTE_LEG_STATE", "0")
            .env("PLANGRAPH_CATALOG_DB", &db)
            .env("XDG_STATE_HOME", &state)
            .env_remove("PLANGRAPH_REQUIRE_BENCH")
            .env_remove("PLANGRAPH_ROUTE_POLICY")
            .arg("tools/plangraph-spawn")
            .arg("--state")
            .arg(&state)
            .args(["route", "--role", role, "--json", "--bench-db"])
            .arg(&db)
            .args(["--card", r#"{"estimate_tokens":60000}"#])
            .args(&extra)
            .output()
            .unwrap();
        let plan: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|_| {
            panic!(
                "{role}: {}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )
        });
        for candidate in plan["candidates"].as_array().unwrap() {
            seen += 1;
            if !candidate["u_core"].is_number()
                || candidate["intelligence"].as_f64() != Some(53.125)
                || candidate["cost_per_task"].as_f64() != Some(0.547)
            {
                missing.push(format!("{role}:{}", candidate["leg"]));
            }
        }
        assert!(
            plan["gaps"].as_array().is_none_or(Vec::is_empty),
            "{role}: {}",
            plan["gaps"]
        );
    }
    assert!(seen > 10, "the routes named only {seen} candidates");
    assert!(
        missing.is_empty(),
        "legs without the fixture measurement: {missing:?}"
    );
}

/// Unsupported windows are usage errors before opening the catalog or fetching data.
#[test]
fn oversized_history_window_is_a_usage_error() {
    for days in ["1000000000000000", "18446744073709551615", "1000000000"] {
        let output = fetch(&["--days", days, "--config", "missing"]);
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("--days is outside"));
    }
}
