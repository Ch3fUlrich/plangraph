use plangraph_cli::slices::{self, SliceKeeper};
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

pub(super) fn write_stock_wrapper(path: &Path) {
    pg_worker_core::executable_test_support::write_private_executable(
        path,
        r#"#!/bin/sh
set -eu
control=$(mktemp -d "$FIXTURE_DIR/slice-cli.XXXXXX")
trap 'rm -rf -- "$control"' EXIT
printf '%s\0' "$@" > "$control/args"
rc=0
PG_TEST_SLICE_ARGS="$control/args" "$FIXTURE_SLICES_HARNESS" --exact slices_fixture::stock_cli_child \
    --nocapture --quiet > "$control/out" || rc=$?
grep -Fxq 'STOCK SLICES OUTPUT' "$control/out" || {
    cat "$control/out" >&2
    exit 2
}
sed '1,/^STOCK SLICES OUTPUT$/d' "$control/out"
exit "$rc"
"#,
    );
}

// Isolate the CLI's exit and console output in a fresh process. The wrapper removes
// libtest's preamble, while the production handler controls stdout, stderr and exit code.
#[test]
fn stock_cli_child() {
    let Some(path) = std::env::var_os("PG_TEST_SLICE_ARGS") else {
        return;
    };
    let bytes = fs::read(path).unwrap();
    let args = bytes
        .strip_suffix(&[0])
        .unwrap()
        .split(|byte| *byte == 0)
        .map(|arg| std::str::from_utf8(arg).unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(args[0], "slices");
    println!("STOCK SLICES OUTPUT");
    std::io::stdout().flush().unwrap();
    let args = &args[1..];
    let code = match std::env::var("FIXTURE_SLICES_LOOPBACK").unwrap().as_str() {
        "0" => {
            assert!(std::env::var_os("PG_URL").is_none());
            assert!(std::env::var_os("PG_TOKEN_FILE").is_none());
            let root = PathBuf::from(std::env::var_os("FIXTURE_DIR").unwrap());
            slices::run_with_keeper(args, || Ok(FileKeeper::open(root)))
        }
        "1" => slices::run(&std::env::vars().collect(), args),
        mode => panic!("unexpected slice fixture mode {mode}"),
    };
    std::process::exit(code);
}

// The command runs in separate processes, so retain the actual definitions across retries.
struct FileKeeper {
    root: PathBuf,
    rows: BTreeMap<String, Value>,
}

impl FileKeeper {
    fn open(root: PathBuf) -> Self {
        let rows = match fs::read(root.join("slice-items.json")) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap(),
            Err(error) if error.kind() == ErrorKind::NotFound => BTreeMap::new(),
            Err(error) => panic!("cannot read slice fixture: {error}"),
        };
        Self { root, rows }
    }

    /// Retain mutations across fixture CLI invocations.
    fn persist(&self) {
        fs::write(
            self.root.join("slice-items.json"),
            serde_json::to_vec(&self.rows).unwrap(),
        )
        .unwrap();
    }

    fn trace(&self, operation: &str) {
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.root.join("slice-requests"))
            .unwrap();
        writeln!(file, "{operation}").unwrap();
    }
}

impl SliceKeeper for FileKeeper {
    fn show(&mut self, key: &str) -> Result<Option<Value>, String> {
        self.trace(key);
        Ok(self.rows.get(key).cloned())
    }

    fn create_items(&mut self, items: Vec<Value>) -> Result<(), String> {
        self.trace("create_items");
        insert_items(&items, &mut self.rows);
        self.persist();
        Ok(())
    }

    fn edit_definition(&mut self, key: &str, fields: Value) -> Result<(), String> {
        self.trace("edit_definition");
        self.rows
            .get_mut(key)
            .unwrap()
            .as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        self.persist();
        Ok(())
    }
}

pub(super) fn verify_file_keeper(root: &Path) {
    let trace = fs::read_to_string(root.join("slice-requests")).unwrap();
    verify_requests(&trace.lines().collect::<Vec<_>>());

    let skill = include_str!("../../../../skills/batch-writer/SKILL.md");
    let (_, example) = skill.split_once("```json\n").unwrap();
    let input = tempfile::NamedTempFile::new_in(root).unwrap();
    fs::write(input.path(), example.split_once("\n```").unwrap().0).unwrap();

    // Exercise stock Keeper admission separately from the file-backed handoff.
    let refusal = Command::new(root.join("fixture-slices-cli"))
        .args(["slices", "define"])
        .arg(input.path())
        .env("FIXTURE_DIR", root)
        .env("FIXTURE_SLICES_HARNESS", std::env::current_exe().unwrap())
        .env("FIXTURE_SLICES_LOOPBACK", "1")
        .env("PG_URL", "fixture://keeper")
        .env_remove("PG_TOKEN_FILE")
        .output()
        .unwrap();
    assert_eq!(refusal.status.code(), Some(2), "{refusal:?}");
    assert_eq!(
        String::from_utf8_lossy(&refusal.stderr).trim(),
        "slices define: PG_TOKEN_FILE required"
    );
}

fn verify_requests(requests: &[impl AsRef<str>]) {
    assert_eq!(
        requests.iter().map(AsRef::as_ref).collect::<Vec<_>>(),
        [FIRST, SECOND, "create_items", FIRST, SECOND],
        "handoff creates both lanes once, and invalid input performs no Keeper I/O"
    );
}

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
        let (admission, slices): (Vec<_>, Vec<_>) = requests
            .iter()
            .partition(|request| request.as_str() == "admit_writer");
        assert_eq!(admission, ["admit_writer", "admit_writer"]);
        verify_requests(&slices);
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
            ["GET", path, _]
                if path.eq_ignore_ascii_case("/v1/show?key=demo%3Afixture&fmt=json") =>
            {
                requests.push("admit_writer".to_owned());
                ("200 OK", json!({"work_exists":{"lanes":[]}}))
            }
            ["GET", path, _] => {
                let key = path
                    .strip_prefix("/v1/show?fmt=json&key=")
                    .unwrap()
                    .replace("%3A", ":")
                    .replace("%3a", ":");
                assert!(
                    matches!(key.as_str(), FIRST | SECOND),
                    "unexpected lookup {key}"
                );
                requests.push(key.clone());
                match rows.get(&key) {
                    Some(row) => ("200 OK", row.clone()),
                    None => ("404 Not Found", json!({"error":"not_found"})),
                }
            }
            ["POST", "/v1/create_items?fmt=json", _] => {
                requests.push("create_items".to_owned());
                let payload: Value = serde_json::from_slice(&body).unwrap();
                insert_items(payload["items"].as_array().unwrap(), &mut rows);
                (
                    "200 OK",
                    json!({
                        "created": [FIRST, SECOND],
                        "attached": [{"key": FIRST, "under": GATE}, {"key": SECOND, "under": GATE}],
                    }),
                )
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

fn insert_items(items: &[Value], rows: &mut BTreeMap<String, Value>) {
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
}
