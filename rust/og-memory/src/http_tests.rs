use super::*;
use std::{
    io::{self, Read, Write},
    net::TcpListener,
    os::unix::fs::OpenOptionsExt,
    sync::mpsc,
    thread,
};

pub(super) const WATCHDOG: Duration = Duration::from_secs(30);
pub(super) const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const OLD_REQUEST_TIMEOUT: Duration = Duration::from_secs(2);
const SLOW_REPLY_DELAY: Duration = Duration::from_millis(300);

#[test]
fn loopback_validation_accepts_only_local_hosts() {
    assert!(loopback("localhost"));
    assert!(loopback("LOCALHOST"));
    for address in [
        std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
        std::net::IpAddr::V6(std::net::Ipv6Addr::LOCALHOST),
    ] {
        assert!(loopback(&address.to_string()));
    }
    assert!(loopback(&format!("[{}]", std::net::Ipv6Addr::LOCALHOST)));
    assert!(!loopback("remote.invalid"));
    assert!(!loopback(&std::net::Ipv4Addr::UNSPECIFIED.to_string()));
}

fn exercise(status: &str, body: &str, hold: bool, write: bool) -> Result<Value, Error> {
    run([status, body], hold, write, None)
}

fn run(reply: [&str; 2], hold: bool, write: bool, slow: Option<Duration>) -> Result<Value, Error> {
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    let base = format!("http://{}/graphs/local", listener.local_addr().unwrap());
    let path = std::env::temp_dir().join(format!(
        "og-http-{}-{:?}",
        std::process::id(),
        thread::current().id()
    ));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .unwrap();
    file.write_all(format!("local-{}", std::process::id()).as_bytes())
        .unwrap();
    let timeout = if hold { REQUEST_TIMEOUT } else { WATCHDOG };
    let mut client = Http::new(&base, &path, timeout).unwrap();
    if let Some(response_budget) = slow.filter(|budget| *budget < timeout) {
        // Apply the short budget to the delayed reply after the request has been sent.
        client.agent = ureq::Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .timeout_global(Some(timeout))
            .timeout_recv_response(Some(response_budget))
            .build()
            .into();
    }
    assert!(client.agent.config().proxy().is_none());
    std::fs::remove_file(path).unwrap();
    let [status, body] = reply.map(str::to_owned);
    let early_timeout = slow.is_some_and(|budget| budget < timeout);
    let (done, complete) = mpsc::channel();
    let (read_request, request_read) = mpsc::channel();
    let server = thread::spawn(move || {
        let fixture = Http::fixture_exchanges(listener, complete);
        let Some(mut stream) = fixture.accept_until_complete() else {
            assert!(early_timeout, "missing fixture request");
            return;
        };
        let (headers, payload) = match Http::read_fixture_request(&mut stream) {
            Err(error)
                if early_timeout
                    && matches!(
                        error.kind(),
                        io::ErrorKind::UnexpectedEof | io::ErrorKind::ConnectionReset
                    ) =>
            {
                return;
            }
            result => result.unwrap(),
        };
        assert!(headers.contains("omnigraph-http-api: 0.13\r\n"));
        assert!(headers.contains(&format!(
            "authorization: bearer local-{}\r\n",
            std::process::id()
        )));
        let payload: Value = serde_json::from_slice(&payload).unwrap();
        assert_eq!(payload["params"]["project"], "global");
        assert_eq!(payload["params"]["count"], 1);
        if write {
            assert!(headers.starts_with("post /graphs/local/mutate/if-graph-commit "));
            assert!(headers.contains("omnigraph-if-graph-commit: before\r\n"));
        } else {
            assert!(headers.starts_with("post /graphs/local/query "));
        }
        read_request.send(()).unwrap();
        if hold {
            fixture.finish();
        } else {
            if !status.is_empty() {
                // One write: the client closes as soon as it rejects a malformed status line, so a
                // response sent piecewise by write! could hit the closed socket.
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                if early_timeout {
                    // Release on the client's response deadline or on a fixture bound well before
                    // the global watchdog. The latter still returns success if the client ignores
                    // its response budget, so the timeout assertion catches that regression.
                    fixture.wait_for_completion(Duration::from_secs(10));
                } else if slow.is_some() {
                    thread::sleep(SLOW_REPLY_DELAY);
                }
                let sent = stream.write_all(response.as_bytes());
                // The short-budget client can close before the delayed reply is sent.
                if slow.is_none() {
                    sent.unwrap();
                }
            }
            drop(stream);
            fixture.finish();
        }
    });
    #[derive(Serialize)]
    struct Params {
        project: &'static str,
        count: u32,
    }
    let request = Request {
        query: "local fake only",
        params: Params {
            project: "global",
            count: 1,
        },
    };
    let result = if write {
        client.mutate(&request, "before")
    } else {
        client.query(&request)
    };
    let _ = done.send(());
    server.join().unwrap();
    if slow != Some(Duration::from_nanos(1)) {
        request_read
            .recv_timeout(WATCHDOG)
            .expect("fixture did not read the request");
    }
    result
}

#[test]
fn conditional_412_is_conflict_without_retry() {
    assert!(matches!(
        exercise("412 Precondition Failed", "{}", false, true),
        Err(Error::Conflict)
    ));
}
#[test]
fn timeout_is_unknown_without_retry() {
    assert!(matches!(
        exercise("200 OK", "{}", true, true),
        Err(Error::Unknown)
    ));
}
#[test]
fn success_preserves_publication_receipt() {
    let result = exercise(
        "200 OK",
        r#"{"commit":{"graphCommitId":"after"}}"#,
        false,
        true,
    )
    .unwrap();
    assert_eq!(result["commit"]["graphCommitId"], "after");
}
#[test]
fn query_sends_typed_params_and_bearer_header() {
    assert!(exercise(
        "200 OK",
        r#"{"graphCommitId":"before","results":[]}"#,
        false,
        false
    )
    .is_ok());
}
#[test]
fn success_survives_a_slow_server() {
    let result = slow_query(WATCHDOG).unwrap();
    assert_eq!(result["graphCommitId"], "delayed");
}
#[test]
fn old_client_budget_expires_before_slow_success() {
    let result = slow_query(OLD_REQUEST_TIMEOUT);
    assert!(matches!(result, Err(Error::Outage)));
}

#[test]
fn client_budget_can_expire_before_connecting() {
    let result = slow_query(Duration::from_nanos(1));
    assert!(matches!(result, Err(Error::Outage)));
}

fn slow_query(timeout: Duration) -> Result<Value, Error> {
    let reply = ["200 OK", r#"{"graphCommitId":"delayed","results":[]}"#];
    run(reply, false, false, Some(timeout))
}

#[test]
fn malformed_write_response_is_unknown() {
    assert!(matches!(
        exercise("200 OK", "invalid", false, true),
        Err(Error::Unknown)
    ));
}

#[test]
fn lost_write_response_is_unknown_without_retry() {
    assert!(matches!(exercise("", "", false, true), Err(Error::Unknown)));
}

fn assert_constructor_rejected(base: &str, timeout: Duration) {
    // A token-loading failure is also Outage: provide a valid file to isolate validation.
    let path = std::env::temp_dir().join(format!(
        "og-http-reject-{}-{:?}",
        std::process::id(),
        thread::current().id()
    ));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .unwrap();
    file.write_all(b"local-test").unwrap();
    let result = Http::new(base, &path, timeout);
    std::fs::remove_file(path).unwrap();
    assert!(matches!(result, Err(Error::Outage)));
}

#[test]
fn constructor_rejects_non_loopback_http() {
    assert_constructor_rejected("http://remote.invalid/graphs/local", Duration::from_secs(1));
}

#[test]
fn constructor_rejects_userinfo() {
    assert_constructor_rejected(
        "https://user@remote.invalid/graphs/local",
        Duration::from_secs(1),
    );
}

#[test]
fn constructor_rejects_zero_timeout() {
    assert_constructor_rejected("https://remote.invalid/graphs/local", Duration::ZERO);
}

#[test]
fn malformed_status_is_unknown_without_retry() {
    assert!(matches!(
        exercise("invalid", "", false, true),
        Err(Error::Unknown)
    ));
}

#[test]
fn non_success_statuses_never_succeed() {
    for status in ["302 Found", "401 Unauthorized", "500 Internal Server Error"] {
        assert!(matches!(
            exercise(status, "{}", false, true),
            Err(Error::Unknown)
        ));
        assert!(matches!(
            exercise(status, "{}", false, false),
            Err(Error::Outage)
        ));
    }
}

#[test]
fn access_checks_health_and_authenticated_project_hub() {
    const OK: &str = r#"{"graph_commit_id":"fixture","row_count":1,"rows":[{"slug":"plangraph"}]}"#;
    const EMPTY: &str = r#"{"graph_commit_id":"fixture","row_count":0,"rows":[]}"#;
    for (graph, health_status, reply, expected) in [
        ("plangraph", "200 OK", Some(("200 OK", OK)), Ok(())),
        ("another", "200 OK", None, Err(AccessError::WrongGraph)),
        (
            "plangraph",
            "503 Service Unavailable",
            None,
            Err(AccessError::HealthUnavailable),
        ),
        ("plangraph", "", None, Err(AccessError::HealthTimeout)),
        (
            "plangraph",
            "200 OK",
            Some(("200 OK", EMPTY)),
            Err(AccessError::MissingHub),
        ),
        (
            "plangraph",
            "200 OK",
            Some(("401 Unauthorized", "")),
            Err(AccessError::Unauthorized),
        ),
        (
            "plangraph",
            "200 OK",
            Some(("403 Forbidden", "")),
            Err(AccessError::Forbidden),
        ),
        (
            "plangraph",
            "200 OK",
            Some(("426 Upgrade Required", "")),
            Err(AccessError::UnsupportedApi),
        ),
        (
            "plangraph",
            "200 OK",
            Some(("200 OK", "{}")),
            Err(AccessError::UnsupportedApi),
        ),
        (
            "plangraph",
            "200 OK",
            Some(("", "")),
            Err(AccessError::ReadTimeout),
        ),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}/graphs/{graph}", listener.local_addr().unwrap());
        let path = std::env::temp_dir().join(format!("og-access-{}", std::process::id()));
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .unwrap();
        write!(file, "local-{}", std::process::id()).unwrap();
        let timeout =
            health_status.is_empty() || reply.is_some_and(|(status, _)| status.is_empty());
        let client = Http::new(
            &base,
            &path,
            if timeout { REQUEST_TIMEOUT } else { WATCHDOG },
        )
        .unwrap();
        std::fs::remove_file(path).unwrap();
        let (done, complete) = mpsc::channel();
        let server = thread::spawn(move || {
            let fixture = Http::fixture_exchanges(listener, complete);
            let mut health = fixture.accept();
            let headers = access_headers(&mut health);
            assert!(headers.starts_with("get /healthz "));
            assert!(!headers.contains("authorization:"));
            if health_status.is_empty() {
                fixture.finish();
                return;
            } else {
                write!(
                    health,
                    "HTTP/1.1 {health_status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
                .unwrap();
            }
            drop(health);
            if let Some((status, body)) = reply {
                let mut query = fixture.accept();
                let headers = access_headers(&mut query);
                assert!(headers.starts_with("post /graphs/plangraph/query "));
                assert!(headers.contains("authorization: bearer "));
                assert!(headers.contains("omnigraph-http-api: 0.13"));
                let length = headers
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length: "))
                    .unwrap()
                    .parse()
                    .unwrap();
                let mut payload = vec![0; length];
                query.read_exact(&mut payload).unwrap();
                let request: Value = serde_json::from_slice(&payload).unwrap();
                assert_eq!(request["params"]["slug"], "plangraph");
                if status.is_empty() {
                    fixture.finish();
                    return;
                } else {
                    write!(query, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
                }
            }
            fixture.finish();
        });
        let result = client.probe_access();
        let _ = done.send(());
        server.join().unwrap();
        assert_eq!(result, expected);
    }
}

fn access_headers(stream: &mut std::net::TcpStream) -> String {
    let mut headers = Vec::new();
    while !headers.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        stream.read_exact(&mut byte).unwrap();
        headers.push(byte[0]);
    }
    String::from_utf8(headers).unwrap().to_ascii_lowercase()
}
