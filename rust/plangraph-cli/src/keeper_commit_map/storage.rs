//! Read a single Keeper project's commit alias graph in a read-only transaction.
use super::Aliases;
use postgres::{Client, Config, NoTls, Transaction};
use std::{collections::BTreeMap, time::Duration};

/// Select a specific keeper schema and avoid printing DSNs or connection diagnostics.
fn connect(env: &BTreeMap<String, String>, project: &str) -> Result<(Client, String), String> {
    if project.is_empty()
        || !project
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
    {
        return Err("invalid keeper project".into());
    }
    let schema = env.get("PG_SCHEMA").ok_or("PG_SCHEMA required")?;
    if schema.is_empty()
        || schema.len() > 63
        || !schema
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        return Err("invalid PG_SCHEMA".into());
    }
    let dsn = env.get("PG_DSN").ok_or("PG_DSN required")?;
    let db = dsn
        .parse::<Config>()
        .map_err(|_| "invalid keeper PostgreSQL configuration")?
        .connect_timeout(Duration::from_secs(5))
        .connect(NoTls)
        .map_err(|_| "cannot connect to keeper PostgreSQL")?;
    Ok((db, schema.clone()))
}

/// Limit every query and require the nominated schema rather than falling back.
fn prepare(tx: &mut Transaction<'_>, schema: &str) -> Result<(), String> {
    tx.batch_execute("SET LOCAL statement_timeout = '60s'")
        .map_err(|_| "cannot set keeper statement timeout")?;
    tx.query_one(
        "SELECT set_config('search_path', quote_ident(nspname), true)
           FROM pg_catalog.pg_namespace WHERE nspname = $1",
        &[&schema],
    )
    .map_err(|_| "cannot select the keeper PostgreSQL schema")?;
    Ok(())
}

/// Read all distinct alias edges for this project in one database observation.
fn stored(tx: &mut Transaction<'_>, project: &str) -> Result<Vec<(String, String)>, String> {
    let exists: bool = tx
        .query_one("SELECT to_regclass('commit_aliases') IS NOT NULL", &[])
        .map_err(|_| "cannot find keeper commit aliases")?
        .get(0);
    if !exists {
        return Ok(Vec::new());
    }
    tx.query(
        "SELECT DISTINCT old_sha, new_sha FROM commit_aliases WHERE project = $1",
        &[&project],
    )
    .map_err(|_| "cannot read keeper commit aliases".into())
    .map(|rows| {
        rows.into_iter()
            .map(|row| (row.get(0), row.get(1)))
            .collect()
    })
}

/// Read the project's alias graph in one read-only database transaction.
pub(crate) fn read(env: &BTreeMap<String, String>, project: &str) -> Result<Aliases, String> {
    let (mut client, schema) = connect(env, project)?;
    let mut tx = client
        .build_transaction()
        .read_only(true)
        .start()
        .map_err(|_| "cannot start keeper alias read")?;
    prepare(&mut tx, &schema)?;
    let pairs = stored(&mut tx, project)?;
    tx.commit().map_err(|_| "cannot finish keeper alias read")?;
    Aliases::from_pairs(pairs.iter().map(|(old, new)| (old, new)))
}

#[cfg(test)]
mod tls_tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::TcpListener,
    };

    /// A server refusing SSL receives only the negotiation packet under sslmode=require.
    #[test]
    fn required_tls_never_sends_a_plaintext_startup() {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut peer, _) = listener.accept().unwrap();
            peer.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let mut request = [0; 8];
            peer.read_exact(&mut request).unwrap();
            assert_eq!(request, [0, 0, 0, 8, 4, 210, 22, 47]);
            peer.write_all(b"N").unwrap();
            assert_eq!(peer.read(&mut request).unwrap(), 0);
        });
        let env = BTreeMap::from([
            (
                "PG_DSN".into(),
                format!("host=127.0.0.1 port={port} user=fixture sslmode=require"),
            ),
            ("PG_SCHEMA".into(), "fixture".into()),
        ]);
        assert!(connect(&env, "fixture").is_err());
        server.join().unwrap();
    }
}
