use super::{
    super::{finished_resume, Fixture},
    runs::{command, deferred, fresh, mode},
};
use serde_json::{json, Value};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    process::{Child, Stdio},
    time::{Duration, Instant},
};

/// Set the split size and private socket used by the writer's real review-parts client.
fn split_socket(fixture: &Fixture) -> (PathBuf, PathBuf) {
    mode(fixture, "split");
    let runtime = fixture.root.path().join("runtime");
    let socket_dir = runtime.join("plangraph");
    pg_worker_core::run::record_io::ensure_private_dir(&socket_dir).unwrap();
    let socket = socket_dir.join("spawnd.sock");
    fs::write(
        fixture
            .root
            .path()
            .join(".config/plangraph/reliability.json"),
        r#"{"review_parts":{"max_files":1}}"#,
    )
    .unwrap();
    (runtime, socket)
}

/// Live split dispatch can run out of a required family after a nonempty preview.
pub(super) fn check_split_deferral_and_recovery() {
    let fixture = Fixture::prepare();
    let (runtime, socket) = split_socket(&fixture);
    let supervisor = Supervisor::start(&fixture, &socket);
    let mut launch = command(&fixture);
    launch.env("XDG_RUNTIME_DIR", &runtime);
    let record = fresh(&fixture, launch);
    deferred(&record, "policy", "split_dispatch");
    super::runs::assert_place_released(&fixture);
    assert_eq!(
        record["review_cause"]["reason"],
        "required_review_family_unavailable"
    );
    let trace = fs::read_to_string(fixture.root.path().join("managed/trace")).unwrap();
    assert_eq!(
        trace
            .lines()
            .filter(|line| line.starts_with("route "))
            .count(),
        2
    );
    assert!(!trace.contains("spawn "));
    assert_eq!(
        fs::read_dir(fixture.root.path().join("state/runs"))
            .unwrap()
            .count(),
        1
    );
    drop(supervisor);
    fs::remove_file(&socket).unwrap();
    // Replace the supervisor's seats with a deterministic response on its public wire.
    let response = split_response(&socket, |request| {
        let group = passing_group(&request["card"], request["prompt"].as_str().unwrap());
        json!({"result":{"content":[{"text":group.to_string()}]}})
    });
    fixture.expire_start_window();
    let mut resume = command(&fixture);
    resume.env("XDG_RUNTIME_DIR", &runtime);
    let ack = fixture.resume_with(resume, &fixture.request());
    assert_eq!(ack["ok"], true, "{ack:#}");
    let resumed = finished_resume(&fixture);
    finish_response(&socket, response);
    assert_eq!(resumed["review"]["verdict"], "ACCEPT", "{resumed:#}");
    assert_eq!(resumed["review"]["head"], resumed["final_head"]);
    assert!(resumed["review"]["seat_run_ids"].as_array().unwrap().len() >= 4);
    assert!(resumed["review_deferred_head"].is_null());
    assert!(resumed["review_cause"].is_null());
}

/// Generic invalid parameters and an unavailable socket remain dispatch failures.
#[test]
fn split_dispatch_errors_do_not_acquire_a_policy_cause() {
    for parameter in [false, true] {
        let fixture = Fixture::prepare();
        let (runtime, socket) = split_socket(&fixture);
        let response = parameter.then(|| {
            split_response(
                &socket,
                |_| json!({"error":{"code":-32602,"message":"required_review_family_unavailable"}}),
            )
        });
        let mut launch = command(&fixture);
        launch.env("XDG_RUNTIME_DIR", &runtime);
        let record = fresh(&fixture, launch);
        if let Some(response) = response {
            finish_response(&socket, response);
        }
        assert_eq!(record["exit_code"], 4, "{record:#}");
        let reason = record["reason"].as_str().unwrap();
        assert!(
            reason.starts_with("review_failed:") && reason.contains("split review supervisor"),
            "{reason}"
        );
        if parameter {
            assert!(
                reason.contains("required_review_family_unavailable"),
                "{reason}"
            );
        }
        assert!(record["review_cause"].is_null(), "{record:#}");
        super::runs::assert_place_released(&fixture);
    }
}

/// Answer each request on the actual review-parts wire protocol.
fn split_response(
    socket: &Path,
    body: impl Fn(Value) -> Value + Send + 'static,
) -> std::thread::JoinHandle<()> {
    let socket = UnixListener::bind(socket).unwrap();
    fs::set_permissions(
        socket.local_addr().unwrap().as_pathname().unwrap(),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    std::thread::spawn(move || loop {
        let (stream, _) = socket.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut stream = BufReader::new(stream);
        let read = |stream: &mut BufReader<UnixStream>| {
            let mut line = String::new();
            stream.read_line(&mut line).unwrap();
            serde_json::from_str::<Value>(&line).unwrap()
        };
        let mut initialize = String::new();
        if stream.read_line(&mut initialize).unwrap() == 0 {
            break;
        }
        let message: Value = serde_json::from_str(&initialize).unwrap();
        assert_eq!(message["method"], "initialize");
        writeln!(
            stream.get_mut(),
            r#"{{"jsonrpc":"2.0","id":1,"result":{{}}}}"#
        )
        .unwrap();
        assert_eq!(read(&mut stream)["method"], "notifications/initialized");
        let call = read(&mut stream);
        assert_eq!(call["params"]["name"], "plangraph_agent_spawn");
        let mut response = body(call["params"]["arguments"].clone());
        response["jsonrpc"] = json!("2.0");
        response["id"] = call["id"].clone();
        writeln!(stream.get_mut(), "{response}").unwrap();
    })
}

/// Stop the test supervisor after the writer has settled and all requests have completed.
fn finish_response(socket: &Path, response: std::thread::JoinHandle<()>) {
    drop(UnixStream::connect(socket).unwrap());
    response.join().unwrap();
}

/// Build a joined receipt for both families on every actual patch scope.
fn passing_group(card: &Value, prompt: &str) -> Value {
    use pg_worker_core::review_split::{
        add_integration_parts, measure_review_patches, plan_review_parts, ReviewLimits,
        REQUIRED_LEGS,
    };
    let checkout = Path::new(card["review_checkout"].as_str().unwrap());
    let base = card["diff_ref"]["base"].as_str().unwrap();
    let head = card["diff_ref"]["head"].as_str().unwrap();
    let criteria_digest = card["review_criteria_digest"].as_str().unwrap();
    let files = measure_review_patches(checkout, base, head, None).unwrap();
    let limits = ReviewLimits::from_policy(&json!({"max_files":1}), &Value::Null);
    let mut plan =
        plan_review_parts(base, head, &files, limits, &Value::Null, "", false, false).unwrap();
    plan.manifest.criteria_digest = criteria_digest.to_owned();
    add_integration_parts(&mut plan, checkout, &files, prompt, None);
    let digest = plan.manifest.digest();
    let mut seats = Vec::new();
    for (legs, families) in REQUIRED_LEGS {
        for (i, part) in plan.manifest.parts.iter().enumerate() {
            let path = part.paths.first().map_or("writer.txt", String::as_str);
            seats.push(json!({
                    "run_id":format!("run-fixtureseat{}", seats.len()), "head_sha":head,
                "host":"fixture-review", "overflow_remote":true, "status":"completed", "role":"review", "exit_code":0,
                    "served_model":legs[0], "served_family":families[0],
                    "chosen_leg":{"id":legs[0], "family":families[0], "tool_mode":"tools", "harness":"opencode"},
                    "witness_kind":"response-side-gateway-call-log",
                    "review_group":{"head":head,"manifest_digest":digest,"patch_digest":part.digest,
                        "index":i+1, "paths":part.paths},
                "stdout_tail":format!("FILES READ: {path}:1\nTEST-GAMING: no\nTESTS: cargo test -p fixture — 1 passed\nHEAD: {head}\nVERDICT: ACCEPT\n"),
                }));
        }
    }
    json!({"manifest":plan.manifest, "manifest_digest":digest, "seats":seats})
}

struct Supervisor(Child);

impl Supervisor {
    /// Start the real launcher on a socket private to the fixture.
    fn start(fixture: &Fixture, socket: &std::path::Path) -> Self {
        let mut command = fixture.command();
        let child = command
            .args(["serve", "--no-scope", "--socket"])
            .arg(socket)
            .arg("--state")
            .arg(fixture.root.path().join("state"))
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let supervisor = Self(child);
        let deadline = Instant::now() + Duration::from_secs(10);
        while UnixStream::connect(socket).is_err() {
            assert!(Instant::now() < deadline, "supervisor socket unavailable");
            std::thread::sleep(Duration::from_millis(25));
        }
        supervisor
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
