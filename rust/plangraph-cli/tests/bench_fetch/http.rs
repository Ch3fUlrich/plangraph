use super::{empty_catalog, entry};
use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// A 403 on page one switches to the free endpoint and fetches its remaining pages.
#[test]
fn v2_live_fetch_falls_back_to_free_and_reads_every_page() {
    let tmp = tempfile::tempdir().unwrap();
    let catalog = empty_catalog(tmp.path());
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let config = tmp.path().join("bench.toml");
    std::fs::write(
        &config,
        format!(
            r#"source_url = "http://{address}/api/v2/language/models"
index_version = "config-fallback"
[[cell]]
model = "second"
harness = "codex"
"#
        ),
    )
    .unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_plangraph"))
        .args(["bench-fetch", "--no-own", "--config"])
        .arg(config)
        .arg("--catalog")
        .arg(&catalog)
        .env("ARTIFICIALANALYSIS_API_KEY", "fixture-key")
        .env(
            "ARTIFICIALANALYSIS_TRUSTED_SOURCE_URL",
            format!("http://{address}/api/v2/language/models"),
        )
        .env("PLANGRAPH_ENV_FILE", tmp.path().join("absent.env"))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    for (target, status, body) in [
        ("/api/v2/language/models?page=1", "403 Forbidden", json!({})),
        (
            "/api/v2/language/models/free?page=1",
            "200 OK",
            page(1, "first", true),
        ),
        (
            "/api/v2/language/models/free?page=2",
            "200 OK",
            page(2, "second", false),
        ),
    ] {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(
                        child.try_wait().unwrap().is_none(),
                        "child exited before {target}"
                    );
                    assert!(Instant::now() < deadline, "no request for {target}");
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("accepting request for {target}: {error}"),
            }
        };
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut request = BufReader::new(&stream);
        let mut line = String::new();
        request.read_line(&mut line).unwrap();
        assert_eq!(line.trim_end(), format!("GET {target} HTTP/1.1"));
        let mut saw_key = false;
        loop {
            line.clear();
            assert!(request.read_line(&mut line).unwrap() > 0);
            if line.trim().is_empty() {
                break;
            }
            saw_key |= line
                .trim_end()
                .eq_ignore_ascii_case("x-api-key: fixture-key");
        }
        assert!(saw_key);
        write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.to_string().len()
        )
        .unwrap();
    }
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["tier"], "free");
    assert_eq!(report["index_version"], "5");
    assert_eq!(report["source_models_stored"], 2);
    assert_eq!(report["rows_written"], 1);
    let provenance: (String, String) = rusqlite::Connection::open(catalog)
        .unwrap()
        .query_row(
            "SELECT source_url, index_version FROM catalog_benchmark_measurements",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(
        provenance,
        (
            format!("http://{address}/api/v2/language/models/free"),
            "5".into()
        )
    );
}

/// A single API page with a distinct model.
fn page(page: u64, slug: &str, has_more: bool) -> Value {
    json!({
        "tier": "free",
        "intelligence_index_version": 5,
        "pagination": {"page": page, "page_size": 1, "total_pages": 2, "has_more": has_more},
        "data": [entry(slug, json!(40.0), json!(0.5))]
    })
}

/// Benchmark ingestion reads telemetry once and never requests the card evidence it does not use.
#[test]
fn bench_fetch_keeps_the_source_snapshot_without_reading_card_evidence() {
    let tmp = tempfile::tempdir().unwrap();
    let catalog = empty_catalog(tmp.path());
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let source = tmp.path().join("source.json");
    std::fs::write(&source, page(1, "first", false).to_string()).unwrap();
    let config = tmp.path().join("bench.toml");
    std::fs::write(
        &config,
        "source_url = 'https://example.invalid/models'\n[[cell]]\nmodel = 'first'\nharness = 'codex'\n",
    )
    .unwrap();
    let token = tmp.path().join("token");
    std::fs::write(&token, "fixture").unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_plangraph"))
        .args(["bench-fetch", "--source"])
        .arg(source)
        .arg("--config")
        .arg(config)
        .arg("--catalog")
        .arg(&catalog)
        .env("PG_URL", format!("http://{address}"))
        .env("PG_TELEMETRY_TOKEN_FILE", token)
        .env("PLANGRAPH_ENV_FILE", tmp.path().join("absent.env"))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut stream = loop {
        match listener.accept() {
            Ok((stream, _)) => break stream,
            Err(error)
                if error.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(error) => panic!("telemetry connection: {error}"),
        }
    };
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut request = String::new();
    std::io::BufRead::read_line(&mut BufReader::new(&stream), &mut request).unwrap();
    assert!(
        request.starts_with("GET /v1/attempts?scope=telemetry&since="),
        "{request}"
    );
    let body = json!({"rows":[{
        "attempt_id":"fixture","card_key":"demo:ONE","role":"review",
        "task_class":"review","requested_model":"first","harness":"codex",
        "started_at":chrono::Utc::now(),"exit_class":"ok",
        "route":{"eligible_n":1,"pin":false,"top5":[],"baselines":{}}
    }]});
    let body = body.to_string();
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    drop(stream);
    // An accidental evidence request hits the closed endpoint and fails the command.
    drop(listener);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["source_models_stored"], 1);
}
