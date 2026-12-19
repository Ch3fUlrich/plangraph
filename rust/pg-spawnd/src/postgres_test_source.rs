//! Backend check for Python tests already identified by their Keeper imports.
use pg_worker_core::pytest_postgres::read_postgres_support;
use std::io::{Read, Write};

/// Render the shared source-only predicate used by the compatibility command.
pub(crate) fn execute(input: impl Read, out: &mut dyn Write) -> Result<(), String> {
    let supported = read_postgres_support(input).map_err(|error| error.to_string())?;
    serde_json::to_writer(out, &supported).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixround_keeper_imports_do_not_make_a_sqlite_fixture_postgres_compatible() {
        for (source, expected) in [
            ("import sqlite3\nimport keeper_util\n", "false"),
            ("import keeper_util\n", "true"),
            ("import sys\n", "true"),
        ] {
            let mut output = Vec::new();
            execute(source.as_bytes(), &mut output).unwrap();
            assert_eq!(output, expected.as_bytes());
        }
    }
}
