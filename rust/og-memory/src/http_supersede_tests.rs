use super::*;
use crate::io::Transport;
use std::{
    io::{Read, Write},
    net::TcpListener,
    os::unix::fs::OpenOptionsExt,
    thread,
    time::Duration,
};

type Seen = Vec<(String, Value)>;

/// Answers one scripted reply per connection and returns every request seen.
fn serve(listener: TcpListener, replies: Vec<(u16, Value)>) -> thread::JoinHandle<Seen> {
    thread::spawn(move || {
        let mut seen = Vec::new();
        for (status, reply) in replies {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(30)))
                .unwrap();
            let mut bytes = Vec::new();
            while !bytes.ends_with(b"\r\n\r\n") {
                let mut byte = [0];
                stream.read_exact(&mut byte).unwrap();
                bytes.push(byte[0]);
            }
            let headers = String::from_utf8(bytes).unwrap().to_lowercase();
            let length = headers
                .lines()
                .find_map(|s| s.strip_prefix("content-length: "))
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            let mut body = vec![0; length];
            stream.read_exact(&mut body).unwrap();
            seen.push((headers, serde_json::from_slice(&body).unwrap()));
            let text = reply.to_string();
            let reason = if status == 200 { "OK" } else { "Failed" };
            write!(
                stream,
                "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                text.len()
            )
            .unwrap();
        }
        seen
    })
}

fn client(listener: &TcpListener) -> Http {
    let path = std::env::temp_dir().join(format!(
        "og-supersede-{}-{:?}",
        std::process::id(),
        thread::current().id()
    ));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .unwrap();
    write!(file, "local-{}", std::process::id()).unwrap();
    let client = Http::new(
        &format!("http://{}/graphs/local", listener.local_addr().unwrap()),
        &path,
        Duration::from_secs(30),
    )
    .unwrap();
    std::fs::remove_file(path).unwrap();
    client
}

fn receipt_json() -> String {
    json!({"graph_commit_id":"publication","created_at":1,"graph_manifest_version":1}).to_string()
}
fn saved() -> Saved {
    Saved {
        envelope: crate::tests::fact(),
        receipt: Receipt(receipt_json()),
        superseded: false,
    }
}
fn rows(row: Value) -> Value {
    json!({"graph_commit_id":"flag","row_count":1,"rows":[row]})
}
fn record() -> Value {
    json!({"project":"global","kind":"Decision","slug":"use-rust","content":"Use typed facts",
        "version":1,"sourceType":"file","sourcePath":"notes.md","sourceHash":"h1",
        "actor":"builder","relationsJson":"[]"})
}
fn state(superseded: bool) -> Value {
    json!({"project":"global","kind":"Decision","slug":"use-rust",
        "receiptJson":receipt_json(),"superseded":superseded})
}
fn flag(replies: Vec<(u16, Value)>) -> (Result<(), Error>, Seen) {
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    let mut http = client(&listener);
    let server = serve(listener, replies);
    let result = http.mark_superseded(&saved(), "base");
    (result, server.join().unwrap())
}
fn committed() -> Value {
    json!({"commit":{"graph_commit_id":"flag","created_at":2,"graph_manifest_version":2}})
}

#[test]
fn supersede_writes_the_flag_with_the_saved_receipt_and_reads_it_back() {
    let (result, seen) = flag(vec![
        (200, committed()),
        (200, rows(record())),
        (200, rows(state(true))),
    ]);
    assert_eq!(result, Ok(()));
    let (headers, body) = &seen[0];
    assert!(headers.contains("omnigraph-if-graph-commit: base\r\n"));
    assert!(body["query"]
        .as_str()
        .unwrap()
        .contains("insert MemorySavedState"));
    assert_eq!(body["params"]["superseded"], true);
    assert_eq!(body["params"]["receiptJson"], receipt_json());
    assert_eq!(seen[1].1["snapshot"], "flag");
}
#[test]
fn supersede_conflict_has_no_readback() {
    let (result, seen) = flag(vec![(412, json!({}))]);
    assert_eq!(result, Err(Error::Conflict));
    assert_eq!(seen.len(), 1);
}
#[test]
fn supersede_readback_without_the_flag_is_unverified() {
    let (result, _) = flag(vec![
        (200, committed()),
        (200, rows(record())),
        (200, rows(state(false))),
    ]);
    assert_eq!(result, Err(Error::Unverified));
}
