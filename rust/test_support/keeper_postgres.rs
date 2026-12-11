//! Run an embedded Python keeper fixture against a disposable PostgreSQL schema.
use std::{path::Path, process::Command};

// Keep cluster creation and its cleanup in the same process as the existing pytest fixture.
const RUN: &str = r#"
import contextlib, os, sys
sys.path.insert(0, sys.argv[1])
for path in filter(None, os.environ.get('PLANGRAPH_TEST_PG_PYTHONPATH', '').split(os.pathsep)):
    sys.path.insert(0, path)
from pgtest import disposable_postgres, postgres_bin, POSTGRES_REFERENCE_REQUEST

supplied = os.environ.get('PLANGRAPH_TEST_PG_DSN')
env = {k: v for k, v in os.environ.items() if not k.startswith('PG') or k == 'PG_BIN'}
directory = postgres_bin(env) if not supplied and os.name == 'posix' else None
if not supplied and directory is None:
    print('SKIP keeper fixture: no local PostgreSQL server tools or test DSN', file=sys.stderr)
    raise SystemExit(77)
try:
    import psycopg
except ImportError:
    if supplied:
        raise
    print('SKIP keeper fixture: psycopg is unavailable', file=sys.stderr)
    raise SystemExit(77)

source, *argv = sys.argv[2:]
with contextlib.nullcontext(supplied) if supplied else disposable_postgres(directory, env) as dsn:
    for key in list(os.environ):
        if (key.startswith('PG') and not key.startswith('PG_')) or key in ('PG_DSN', 'PG_SCHEMA', 'PG_KEEPER_BACKEND'):
            del os.environ[key]
    os.environ.update(PG_DSN=dsn, PG_KEEPER_BACKEND='postgres')
    exec(POSTGRES_REFERENCE_REQUEST, {})
    sys.argv = ['keeper-fixture', *argv]
    exec(compile(source, '<keeper-fixture>', 'exec'), {'__name__': '__main__'})
"#;

/// The first argument is Python source, followed by that fixture's argv.
pub fn command() -> Command {
    let mut command = crate::test_python::command();
    command
        .args(["-c", RUN])
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools"));
    command
}
