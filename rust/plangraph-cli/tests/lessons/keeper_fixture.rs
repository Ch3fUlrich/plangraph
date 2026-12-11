use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Output};
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

pub(super) fn command() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_plangraph"));
    command
        .arg("lessons")
        .env_remove("PG_URL")
        .env_remove("PG_TOKEN_FILE");
    command
}

pub(super) fn lessons(catalogue: &Path, args: &[&str]) -> Output {
    command()
        .args(args)
        .arg("--catalogue")
        .arg(catalogue)
        .output()
        .unwrap()
}

pub(super) fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

pub(super) fn keeper(
    path: &Path,
    responses: Vec<(&'static str, Value)>,
) -> (Command, Receiver<(String, Value)>) {
    let token = path.parent().unwrap().join("fixture-token");
    fs::write(&token, "fixture-token").unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut command = command();
    command
        .env(
            "PG_URL",
            format!("http://{}", listener.local_addr().unwrap()),
        )
        .env("PG_TOKEN_FILE", token);
    let (sent, received) = mpsc::channel();
    std::thread::spawn(move || {
        for (status, body) in responses {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(30)))
                .unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut request = String::new();
            reader.read_line(&mut request).unwrap();
            let mut length = 0;
            let mut has_token = false;
            for line in reader.by_ref().lines() {
                let line = line.unwrap().to_ascii_lowercase();
                if line.is_empty() {
                    break;
                }
                if let Some(value) = line.strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
                has_token |= line == "authorization: bearer fixture-token";
            }
            assert!(has_token, "{request}");
            let mut input = vec![0; length];
            reader.read_exact(&mut input).unwrap();
            let input = if input.is_empty() {
                Value::Null
            } else {
                serde_json::from_slice(&input).unwrap()
            };
            sent.send((request, input)).unwrap();
            let body = body.to_string();
            write!(stream, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        }
    });
    (command, received)
}

pub(super) fn item(key: &str, state: &str, seen: usize) -> Value {
    json!({"key":key,"state":state,"title":"Fixture lesson","description":"Fixture cause",
           "incidents":vec![json!({"text":"earlier note"}); seen]})
}

pub(super) fn seen(
    path: &Path,
    key: &str,
    state: &str,
    previous: usize,
    note: &str,
) -> (Output, Receiver<(String, Value)>) {
    let full_key = if key.contains(':') {
        key.to_owned()
    } else {
        format!("plangraph:{key}")
    };
    let mut responses = vec![("200 OK", item(&full_key, state, previous))];
    if !matches!(state, "done" | "cancelled") {
        responses.push(("200 OK", json!({"key":full_key,"text":note})));
    }
    let (mut command, requests) = keeper(path, responses);
    let output = command
        .args(["seen", key, "--note", note, "--catalogue"])
        .arg(path)
        .output()
        .unwrap();
    (output, requests)
}
