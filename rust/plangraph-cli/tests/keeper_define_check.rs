#[path = "../../test_support/keeper_postgres.rs"]
mod keeper_postgres;
#[path = "../../test_support/python.rs"]
mod test_python;

#[test]
fn define_check_reports_batch_errors_without_creating_items_or_events() {
    let output = keeper_postgres::command()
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
