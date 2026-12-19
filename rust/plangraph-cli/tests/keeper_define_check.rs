#[path = "../../test_support/keeper_postgres.rs"]
mod keeper_postgres;
#[path = "../../test_support/python.rs"]
mod test_python;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Command, Output};
use std::time::Duration;

/// Model the Keeper release immediately before create previews were introduced.
#[test]
fn define_check_cannot_create_on_a_legacy_keeper() {
    for cli in [native_cli(), pg_cli()] {
        let (output, writes) = preview_against(cli, false, "");
        assert_eq!(writes, 0, "a legacy Keeper would have created the batch");
        assert_eq!(output.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&output.stderr)
            .contains("does not support definition previews"));
    }
}

/// A malformed success reply must surface as a refusal before any output is emitted.
#[test]
fn define_check_refuses_a_success_reply_without_checked_items() {
    let (output, writes) = preview_against(native_cli(), true, r#"{"created":["demo:VALID"]}"#);
    assert_eq!(writes, 0);
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("response missing checked items"));
}

/// The preview's request guard must still allow validation on a current Keeper.
#[test]
fn define_check_accepts_a_successful_preview() {
    let (output, writes) = preview_against(native_cli(), true, r#"{"checked":["demo:VALID"]}"#);
    assert_eq!(writes, 0);
    assert!(output.status.success(), "{:?}", output.stderr);
    assert_eq!(output.stdout, b"checked 1 item(s)\n");
}

/// Both check entry points preview the same parent and tier from a definition file.
#[test]
fn define_check_normalizes_the_definition_envelope_in_rust() {
    let expected = serde_json::json!([{"project":"demo","id":"VALID",
                                     "under":"demo:GOAL","review_tier":"high"}]);
    let file = serde_json::json!({"parent":"demo:GOAL",
                                 "items":[{"project":"demo","id":"VALID"}]});
    for mut cli in [native_cli(), native_json_cli(), pg_json_cli()] {
        cli.args(["--tier", "high"]);
        let (output, writes) = preview_batch(
            cli,
            true,
            r#"{"checked":["demo:VALID"]}"#,
            &file,
            expected.clone(),
        );
        assert_eq!(writes, 0);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

/// Native JSON previews use the same request guard.
#[test]
fn native_json_define_check_uses_the_guarded_preview() {
    let (refused, writes) = preview_against(native_json_cli(), false, "");
    assert_eq!(writes, 0);
    assert_eq!(refused.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("does not support definition previews")
    );
    let (checked, writes) =
        preview_against(native_json_cli(), true, r#"{"checked":["demo:VALID"]}"#);
    assert_eq!(writes, 0);
    assert!(checked.status.success(), "{:?}", checked.stderr);
    assert_eq!(checked.stdout, b"{\"checked\":[\"demo:VALID\"]}\n");
}

/// The compatibility entry preserves JSON output and the preview request guard.
#[test]
fn pg_define_check_uses_the_guarded_preview() {
    let (refused, writes) = preview_against(pg_json_cli(), false, "");
    assert_eq!(writes, 0);
    assert_eq!(refused.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("does not support definition previews")
    );
    let (checked, writes) = preview_against(pg_json_cli(), true, r#"{"checked":["demo:VALID"]}"#);
    assert_eq!(writes, 0);
    assert!(checked.status.success(), "{:?}", checked.stderr);
    assert_eq!(checked.stdout, b"{\"checked\":[\"demo:VALID\"]}\n");
}

/// Without the native preview binary, the compatibility command refuses before sending a write.
#[test]
fn pg_define_check_refuses_without_a_native_parser() {
    let fixture = tempfile::tempdir().unwrap();
    let definitions = fixture.path().join("items.json");
    std::fs::write(&definitions, r#"[{"project":"demo","id":"VALID"}]"#).unwrap();
    let output = test_python::command()
        .env_remove("PLANGRAPH_BIN")
        .env("PLANGRAPH_KEEPER_PARSER", fixture.path().join("missing"))
        .args([
            "-c",
            r#"
from types import SimpleNamespace
from unittest.mock import patch
import sys
from plangraph.keeper.cli_output_verbs import cmd_define

args = SimpleNamespace(check=True, edit=False, file=sys.argv[1], tier=None)
session = SimpleNamespace(_url='http://127.0.0.1:1', json_mode=True)
with patch('plangraph.keeper.cli_verbs.write') as write:
    assert cmd_define(args, session) == 2
    write.assert_not_called()
"#,
        ])
        .arg(definitions)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}

/// The compatibility parser refuses invalid input locally, including malformed standard input.
#[test]
fn pg_define_check_refuses_bad_definitions_without_a_traceback() {
    let fixture = tempfile::tempdir().unwrap();
    let missing = fixture.path().join("missing.json");
    let malformed = fixture.path().join("malformed.json");
    std::fs::write(&malformed, "{").unwrap();
    for (file, diagnostic) in [
        (missing.as_path(), "read definitions"),
        (malformed.as_path(), "parse definitions"),
        (std::path::Path::new("-"), "parse definitions"),
    ] {
        let mut command = pg_cli();
        let mut process = command
            .args(["--check", "--file"])
            .arg(file)
            .stdin(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        process.stdin.take().unwrap().write_all(b"{").unwrap();
        let output = process.wait_with_output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{stderr}");
        assert!(stderr.contains(diagnostic), "{stderr}");
        assert!(!stderr.contains("Traceback"), "{stderr}");
    }
}

/// Invoke the Python console entry point with the checkout-built preview binary.
fn pg_cli() -> Command {
    let mut command = test_python::command();
    command
        .env_remove("PLANGRAPH_BIN")
        .args(["-m", "plangraph.keeper.cli", "define"])
        .env("PLANGRAPH_KEEPER_PARSER", env!("CARGO_BIN_EXE_plangraph"));
    command
}

/// The compatibility entry forwards through the installed native supervisor.
#[test]
fn pg_define_check_bypasses_path_wrappers() {
    let fixture = tempfile::tempdir().unwrap();
    let source = fixture.path().join("parser.rs");
    let parser = fixture
        .path()
        .join(format!("preview-parser{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(
        &source,
        r#"fn main() {
    for arg in std::env::args().skip(1) {
        println!("{arg}");
    }
    std::process::exit(2);
}"#,
    )
    .unwrap();
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let compiled = Command::new(rustc)
        .arg(&source)
        .arg("-o")
        .arg(&parser)
        .output()
        .unwrap();
    assert!(compiled.status.success(), "{compiled:?}");

    let output = pg_json_cli()
        .env("PATH", fixture.path())
        .env("PLANGRAPH_KEEPER_PARSER", parser)
        .args([
            "--check",
            "--file=fixture.json",
            "--tier=high",
            "--url=http://127.0.0.1:1",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let args: Vec<_> = std::str::from_utf8(&output.stdout)
        .unwrap()
        .lines()
        .collect();
    assert_eq!(
        args,
        [
            "keeper",
            "define",
            "--check",
            "--file=fixture.json",
            "--tier=high",
            "--url=http://127.0.0.1:1",
            "--json",
        ]
    );
}
/// A missing or relative parser is a usage refusal at the Python compatibility entry point.
#[test]
fn pg_define_check_refuses_unavailable_parser() {
    let home = tempfile::tempdir().unwrap();
    let missing = home.path().join("missing-parser");
    for parser in [
        None,
        Some(missing.as_path()),
        Some(std::path::Path::new("relative-parser")),
    ] {
        let mut cli = pg_json_cli();
        cli.env("HOME", home.path())
            .env("USERPROFILE", home.path())
            .env("PATH", "")
            .env_remove("PG_KEEPER_POLICY_BIN")
            .args(["--check", "--file", "unused.json"]);
        match parser {
            Some(path) => cli.env("PLANGRAPH_KEEPER_PARSER", path),
            None => cli
                .env_remove("PLANGRAPH_KEEPER_PARSER")
                .env_remove("PLANGRAPH_BIN"),
        };
        let output = cli.output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{stderr}");
        assert_eq!(stderr.lines().count(), 1, "{stderr}");
        assert!(stderr.contains("keeper preview"), "{stderr}");
        assert!(output.stdout.is_empty());
    }
}

/// Invoke the compiled standalone definition check.
fn native_cli() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_plangraph"));
    command.args(["keeper", "define"]);
    command
}

/// Invoke the compiled definition check with JSON output.
fn native_json_cli() -> Command {
    let mut command = native_cli();
    command.arg("--json");
    command
}

/// Invoke the Python entry point with JSON output.
fn pg_json_cli() -> Command {
    let mut command = pg_cli();
    command
        .env("PLANGRAPH_BIN", env!("CARGO_BIN_EXE_plangraph"))
        .arg("--json");
    command
}

/// Serve one request and count creates according to the deployment's dispatch rules.
fn preview_against(
    command: Command,
    previews: bool,
    success_reply: &'static str,
) -> (Output, usize) {
    let items = serde_json::json!([{"project":"demo","id":"VALID"}]);
    preview_batch(command, previews, success_reply, &items, items.clone())
}

/// Serve a preview and assert the normalized contents of the request.
fn preview_batch(
    mut command: Command,
    previews: bool,
    success_reply: &'static str,
    payload: &serde_json::Value,
    items: serde_json::Value,
) -> (Output, usize) {
    let home = tempfile::tempdir().unwrap();
    let token = home.path().join("token");
    let file = home.path().join("definitions.json");
    std::fs::write(&token, "fixture-token").unwrap();
    std::fs::write(&file, payload.to_string()).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let url = format!("http://{address}");
    let server = std::thread::spawn(move || {
        let (mut connection, _) = listener.accept().unwrap();
        connection
            .set_read_timeout(Some(Duration::from_secs(60)))
            .unwrap();
        let mut reader = BufReader::new(&mut connection);
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap() == 0 {
            return 0;
        }
        assert_eq!(line.trim_end(), "POST /v1/create_items?fmt=json HTTP/1.1");
        let mut idempotency = false;
        let mut length = 0;
        loop {
            line.clear();
            reader.read_line(&mut line).unwrap();
            let Some((field, value)) = line.trim_end().split_once(':') else {
                break;
            };
            if field.eq_ignore_ascii_case("idempotency-key") {
                idempotency = true;
            }
            if field.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse().unwrap();
            }
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body, serde_json::json!({"items": items, "check": true}));
        let (writes, status, reply) = match (previews, idempotency) {
            (true, _) => (0, "200 OK", success_reply),
            (false, true) => (
                0,
                "400 Bad Request",
                r#"{"error":"validation","msg":"idempotency key is unsupported for this write verb"}"#,
            ),
            (false, false) => (1, "200 OK", r#"{"created":["demo:VALID"]}"#),
        };
        write!(
            connection,
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
            reply.len()
        )
        .unwrap();
        writes
    });
    let output = command
        .args(["--check", "--file"])
        .arg(file)
        .env("PG_URL", url)
        .env("PG_TOKEN_FILE", token)
        .env("PLANGRAPH_ENV_FILE", home.path().join("empty.env"))
        .output()
        .unwrap();
    // Release accept if the child failed before connecting.
    drop(TcpStream::connect(address));
    (output, server.join().unwrap())
}

/// Python Keeper policy requests use the checkout-built binary even with a cleared PATH.
#[test]
fn round2_keeper_policy_uses_the_checkout_binary() {
    let mut command = test_python::command();
    command.env("PATH", "");
    assert!(test_python::use_cargo_binary(&mut command, "plangraph"));
    let selected = command
        .get_envs()
        .find_map(|(key, value)| (key == "PG_KEEPER_POLICY_BIN").then_some(value).flatten());
    let built = test_python::cargo_binary("plangraph").expect("checkout-built plangraph");
    assert_eq!(selected, Some(built.as_os_str()));
}

/// Exercise both clients against the Keeper's real validators and disposable storage.
#[test]
fn define_check_reports_batch_errors_without_creating_items_or_events() {
    let Some(mut command) = keeper_postgres::command() else {
        return;
    };
    assert!(test_python::use_cargo_binary(&mut command, "plangraph"));
    command.env("PLANGRAPH_BIN", env!("CARGO_BIN_EXE_plangraph"));
    command.env("PLANGRAPH_KEEPER_PARSER", env!("CARGO_BIN_EXE_plangraph"));
    let output = command
        .args([CASE, env!("CARGO_BIN_EXE_plangraph")])
        .output()
        .expect("run the Keeper CLI against a temporary store");
    if output.status.code() == Some(77) {
        eprintln!("{}", String::from_utf8_lossy(&output.stderr));
        return;
    }
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

const CASE: &str = r#"
import tempfile
import json
import os
import subprocess
import sys
import threading
from pathlib import Path
from types import SimpleNamespace
from plangraph.keeper import auth, config, db
from plangraph.keeper.api import KeeperHandler, KeeperHTTPServer
from plangraph.keeper.cli import build_parser
from plangraph.keeper.cli_output_verbs import cmd_define
from plangraph.keeper.cli_verbs import Session
from plangraph.keeper.errors import Refused
from plangraph.keeper.store import Store

def lane(id, **changes):
    return dict({'project': 'demo', 'id': id, 'kind': 'lane', 'title': id,
            'description': 'Why: cover define\nHow: check before writing',
            'done_criteria': 'The test passes', 'under': 'demo:GOAL'}, **changes)

with tempfile.TemporaryDirectory() as directory:
    root = Path(directory)
    database = root / 'keeper.db'
    conn = db.open_db(database, create=True)
    token = auth.add_principal(conn, 'router', 'router', [])
    principal = auth.authenticate(conn, token)
    store = Store(conn)
    store.create_items(principal, [{'project': 'demo', 'id': 'GOAL', 'kind': 'goal',
                                    'title': 'Goal', 'description': 'Why: test\nHow: create'}])
    handler = object.__new__(KeeperHandler)
    handler.server = SimpleNamespace(store=store)
    def create(items, **flags):
        return handler._write('create_items', {'items': items, **flags}, principal)
    def state():
        from psycopg import sql
        names = conn.execute(
            "SELECT tablename FROM pg_tables WHERE schemaname=current_schema() ORDER BY tablename"
        ).fetchall()
        return {row[0]: conn._raw.execute(sql.SQL(
            "SELECT to_jsonb(entry)::text FROM {} AS entry ORDER BY 1"
        ).format(sql.Identifier(row[0]))).fetchall() for row in names}
    before = state()
    try:
        create([lane('TITLE', title='x' * 201), lane('BODY', description='Why: short'),
                lane('CHECK', done_criteria=''), lane('EDGE', under='demo:MISSING')], check=True)
    except Refused as exc:
        for text in ('item 1: validation: title exceeds', 'item 2: missing_why_how',
                     'item 3: done_criteria_missing', 'item 4: not_found'):
            assert text in exc.msg, exc.msg
    else:
        raise AssertionError('invalid batch passed check')
    assert state() == before
    good = [lane('VALID')]
    assert create(good, check=True)['checked'] == ['demo:VALID']
    path = Path(directory) / 'definitions.json'
    path.write_text(json.dumps({'items': good}), encoding='utf-8')
    settings = root / 'keeper.json'
    snapshot = root / 'snapshot.json'
    settings.write_text(json.dumps({'db': str(database), 'snapshot': str(snapshot),
                                   'bind': '127.0.0.1:0'}), encoding='utf-8')
    settings.chmod(0o600)
    token_file = root / 'token'
    token_file.write_text(token, encoding='utf-8')
    os.environ['PG_TOKEN_FILE'] = str(token_file)
    os.environ.pop('PLANGRAPH_BUS_INVENTORY', None)
    server = KeeperHTTPServer(('127.0.0.1', 0), store, config.load_config(settings))
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        url = f'http://127.0.0.1:{server.server_address[1]}'
        args = build_parser().parse_args(['define', '--check', '--file', str(path)])
        assert cmd_define(args, Session(url=url)) == 0
        if len(sys.argv) > 1:
            result = subprocess.run([sys.argv[1], 'keeper', 'define', '--check', '--file', str(path)],
                                    env=dict(os.environ, PG_URL=url,
                                             PLANGRAPH_ENV_FILE=str(root / 'empty.env')),
                                    capture_output=True, text=True, timeout=15)
            assert result.returncode == 0, result.stderr
            assert result.stdout.strip() == 'checked 1 item(s)', result.stdout
        assert not snapshot.exists()
    finally:
        server.shutdown()
        thread.join()
        server.server_close()
    assert state() == before
    assert create(good)['created'] == ['demo:VALID']
"#;
