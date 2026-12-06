use super::*;
use std::{
    io::{Read, Write},
    net::TcpListener,
    os::unix::fs::OpenOptionsExt,
    thread,
};

/// One GET exchange: returns the request head the server saw and the client result.
fn exchange(status: u16, body: &str) -> (String, Result<String, Error>) {
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    let path = std::env::temp_dir().join(format!(
        "og-schema-{}-{:?}",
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
    let body = body.to_owned();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            let mut byte = [0];
            stream.read_exact(&mut byte).unwrap();
            head.push(byte[0]);
        }
        write!(
            stream,
            "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        String::from_utf8(head).unwrap().to_lowercase()
    });
    let result = client.schema_source();
    (server.join().unwrap(), result)
}

#[test]
fn schema_is_read_with_the_contract_header_and_bearer() {
    let (head, result) = exchange(200, r#"{"schema_source":"node A {\n}\n"}"#);
    assert!(head.starts_with("get /graphs/local/schema "));
    assert!(head.contains("omnigraph-http-api: 0.13\r\n"));
    assert!(head.contains("authorization: bearer local-"));
    assert_eq!(result, Ok("node A {\n}\n".into()));
}
#[test]
fn schema_errors_fail_closed() {
    assert_eq!(exchange(403, "{}").1, Err(Error::Outage));
    assert_eq!(exchange(200, "{}").1, Err(Error::Unverified));
}
