use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, ErrorKind, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::Command,
    thread::{self, JoinHandle},
    time::Duration,
};

const TOKEN: &str = "fixture-slices";
const FIRST: &str = "plangraph:EXAMPLE-SLICE";
const SECOND: &str = "plangraph:SECOND-SLICE";
const GATE: &str = "plangraph:EXAMPLE-GATE";
const PARENT: &str = "plangraph:EXAMPLE-PARENT";

pub(super) const REGISTER: &str = r#"    if [ "$FIXTURE_SLICES_LOOPBACK" = 1 ]; then
        exec "$FIXTURE_SLICES_CLI" "$@"
    fi
    # Run the stock CLI through validation and DONE gating without Keeper authority.
    rc=0
    "$FIXTURE_SLICES_CLI" "$@" 2>"$FIXTURE_DIR/slice-validation.stderr" || rc=$?
    [ "$rc" = 0 ] && exit 0
    if [ "$rc" != 2 ] || [ "$(cat "$FIXTURE_DIR/slice-validation.stderr")" != 'slices define: PG_TOKEN_FILE required' ]; then
        cat "$FIXTURE_DIR/slice-validation.stderr" >&2
        exit "$rc"
    fi
    if [ -f "$FIXTURE_DIR/slice-created" ]; then
        printf '%s\n' '{"created":[],"existing":["plangraph:EXAMPLE-SLICE","plangraph:SECOND-SLICE"]}'
    else
        : >"$FIXTURE_DIR/slice-created"
        printf '%s\n' '{"created":["plangraph:EXAMPLE-SLICE","plangraph:SECOND-SLICE"],"existing":[]}'
    fi
    exit 0
"#;

pub(super) struct KeeperStub {
    address: SocketAddr,
    token: PathBuf,
    server: Option<JoinHandle<Vec<String>>>,
}

impl KeeperStub {
    pub(super) fn start(root: &Path) -> Self {
        let token = root.join("slice-fixture-token");
        fs::write(&token, TOKEN).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || serve(listener));
        Self {
            address,
            token,
            server: Some(server),
        }
    }

    pub(super) fn configure(&self, command: &mut Command) {
        command
            .env("PG_URL", format!("http://{}", self.address))
            .env("PG_TOKEN_FILE", &self.token);
    }

    pub(super) fn verify(mut self) {
        let requests = self.stop().unwrap().unwrap();
        assert_eq!(
            requests,
            [FIRST, SECOND, "create_items", FIRST, SECOND],
            "handoff creates both lanes once, and invalid input performs no Keeper I/O"
        );
    }

    fn stop(&mut self) -> Option<thread::Result<Vec<String>>> {
        let server = self.server.take()?;
        // EOF on a fresh connection ends the disposable server.
        drop(TcpStream::connect(self.address));
        Some(server.join())
    }
}

impl Drop for KeeperStub {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

fn serve(listener: TcpListener) -> Vec<String> {
    let mut rows: BTreeMap<String, Value> = BTreeMap::new();
    let mut requests = Vec::new();
    for stream in listener.incoming() {
        let mut stream = stream.unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut reader = BufReader::new(&mut stream);
        let mut request = String::new();
        if reader.read_line(&mut request).unwrap() == 0 {
            break;
        }
        let mut length = 0;
        let mut authorized = false;
        loop {
            let mut header = String::new();
            assert_ne!(reader.read_line(&mut header).unwrap(), 0);
            if header == "\r\n" {
                break;
            }
            let (name, value) = header.split_once(':').unwrap();
            if name.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse().unwrap();
            }
            if name.eq_ignore_ascii_case("authorization") {
                authorized = value.trim() == format!("Bearer {TOKEN}");
            }
        }
        assert!(authorized);
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();

        let (status, reply) = match request.split_whitespace().collect::<Vec<_>>().as_slice() {
            ["GET", path, _] => {
                let key = path.strip_prefix("/v1/show?fmt=json&key=").unwrap();
                assert!(matches!(key, FIRST | SECOND), "unexpected lookup {key}");
                requests.push(key.to_owned());
                match rows.get(key) {
                    Some(row) => ("200 OK", row.clone()),
                    None => ("404 Not Found", json!({"error":"not_found"})),
                }
            }
            ["POST", "/v1/create_items?fmt=json", _] => {
                requests.push("create_items".to_owned());
                ("200 OK", create(&body, &mut rows))
            }
            _ => panic!("unexpected Keeper request {request:?}"),
        };
        let body = reply.to_string();
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        if let Err(error) = stream.write_all(response.as_bytes()) {
            // The client can close a missing-key lookup as soon as it reads the 404 headers.
            assert!(
                status == "404 Not Found" && error.kind() == ErrorKind::ConnectionReset,
                "failed to send Keeper fixture response {status}: {error}"
            );
        }
    }
    requests
}

fn create(body: &[u8], rows: &mut BTreeMap<String, Value>) -> Value {
    let payload: Value = serde_json::from_slice(body).unwrap();
    let items = payload["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    for (item, key) in items.iter().zip([FIRST, SECOND]) {
        let (project, id) = key.split_once(':').unwrap();
        assert_eq!(item["project"], project);
        assert_eq!(item["id"], id);
        assert_eq!(item["slice_parent"], PARENT);
        assert_eq!(item["under"], GATE);
        // Keeper's show response carries the definition and the active dependents.
        let row = json!({
            "key": key, "kind": item["kind"], "title": item["title"],
            "description": item["description"], "done_criteria": item["done_criteria"],
            "unblocks": [GATE],
        });
        assert!(rows.insert(key.to_owned(), row).is_none());
    }
    json!({
        "created": [FIRST, SECOND],
        "attached": [{"key": FIRST, "under": GATE}, {"key": SECOND, "under": GATE}],
    })
}
