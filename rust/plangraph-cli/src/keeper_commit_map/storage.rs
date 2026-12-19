use super::{is_oid, is_zero, Aliases, CommitMap};
use postgres::{Client, Config, IsolationLevel, NoTls, Transaction};
use serde_json::{json, Value};
use std::{collections::BTreeMap, path::Path, time::Duration};

const TABLE: &str = "
    CREATE TABLE IF NOT EXISTS commit_aliases (
        project text NOT NULL,
        old_sha text NOT NULL,
        new_sha text NOT NULL,
        digest text NOT NULL,
        map_sha256 text GENERATED ALWAYS AS (digest) STORED,
        source text NOT NULL DEFAULT 'git-filter-repo commit-map',
        imported_at timestamptz NOT NULL DEFAULT current_timestamp,
        PRIMARY KEY (project, digest, old_sha),
        CHECK (old_sha ~ '^([0-9a-f]{40}|[0-9a-f]{64})$' AND old_sha !~ '^0+$'),
        CHECK (new_sha ~ '^[0-9a-f]+$' AND length(old_sha) = length(new_sha)),
        CHECK (digest ~ '^[0-9a-f]{64}$')
    )";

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

/// Inspect evidence rows carrying a full commit object name for the project.
fn evidence(tx: &mut Transaction<'_>, project: &str) -> Result<Vec<String>, String> {
    tx.query(
        "SELECT COALESCE(NULLIF(ref::jsonb->>'sha', ''), ref::jsonb->>'commit')
           FROM evidence JOIN items USING (key)
          WHERE items.project = $1",
        &[&project],
    )
    .map_err(|_| "cannot inspect keeper evidence rows".into())
    .map(|rows| {
        rows.into_iter()
            .filter_map(|row| row.get::<_, Option<String>>(0))
            .filter(|sha| is_oid(sha) && !is_zero(sha))
            .collect()
    })
}

/// Record all pairs and their source digest in the caller's transaction.
fn insert(tx: &mut Transaction<'_>, project: &str, map: &CommitMap) -> Result<u64, String> {
    tx.batch_execute(TABLE)
        .map_err(|_| "cannot create keeper commit aliases")?;
    let canonical: bool = tx.query_one(
        "SELECT EXISTS (SELECT FROM pg_attribute WHERE attrelid = 'commit_aliases'::regclass AND attname = 'digest' AND NOT attisdropped)",
        &[],
    ).map_err(|_| "cannot inspect keeper commit aliases")?.get(0);
    let digest = if canonical { "digest" } else { "map_sha256" };
    let statement = format!(
        "INSERT INTO commit_aliases (project, old_sha, new_sha, {digest})
             SELECT $1, edge.old_sha, edge.new_sha, $4
               FROM unnest($2::text[], $3::text[]) AS edge(old_sha, new_sha)
             ON CONFLICT (project, {digest}, old_sha) DO NOTHING"
    );
    let (old, new): (Vec<_>, Vec<_>) = map.pairs.iter().unzip();
    let mut inserted = 0;
    for (old, new) in old.chunks(8192).zip(new.chunks(8192)) {
        inserted += tx
            .execute(&statement, &[&project, &old, &new, &map.digest])
            .map_err(|_| "cannot record keeper commit aliases")?;
    }
    Ok(inserted)
}

/// Apply a validated file atomically, or report its effect using a read-only transaction.
pub(crate) fn load(
    env: &BTreeMap<String, String>,
    project: &str,
    file: &Path,
    dry_run: bool,
) -> Result<(Value, u64), String> {
    let bytes = std::fs::read(file).map_err(|error| format!("cannot read commit-map: {error}"))?;
    let map = CommitMap::parse(&bytes)?;
    let (mut client, schema) = connect(env, project)?;
    let mut transaction = client.build_transaction();
    if dry_run {
        transaction = transaction
            .read_only(true)
            .isolation_level(IsolationLevel::RepeatableRead);
    }
    let mut tx = transaction
        .start()
        .map_err(|_| "cannot start keeper commit-map transaction")?;
    prepare(&mut tx, &schema)?;
    if !dry_run {
        // Serialize imports through validation, including creation of the alias relation.
        tx.query_one(
            "SELECT pg_advisory_xact_lock(hashtext('keeper commit aliases'), hashtext($1))",
            &[&schema],
        )
        .map_err(|_| "cannot lock keeper commit aliases")?;
    }
    let previous = stored(&mut tx, project)?;
    let aliases = Aliases::from_pairs(
        previous
            .iter()
            .map(|(old, new)| (old, new))
            .chain(&map.pairs),
    )?;
    let audit = aliases.audit(evidence(&mut tx, project)?);
    let inserted = if dry_run {
        0
    } else {
        insert(&mut tx, project, &map)?
    };
    tx.commit()
        .map_err(|_| "cannot commit keeper commit-map transaction")?;
    let report = json!({
        "project": project,
        "digest": map.digest,
        "pairs": map.pairs.len(),
        "dry_run": dry_run,
        "evidence_rows": audit.evidence_rows,
        "mapped_evidence_rows": audit.mapped_evidence_rows,
        "unmapped_shas": audit.unmapped_shas,
        "removed_shas": audit.removed_shas,
    });
    Ok((report, inserted))
}

/// Read the project's alias graph in one read-only database transaction.
pub(crate) fn read(
    env: &BTreeMap<String, String>,
    project: &str,
    require_keeper: bool,
) -> Result<Aliases, String> {
    let (mut client, schema) = connect(env, project)?;
    let mut tx = client
        .build_transaction()
        .read_only(true)
        .start()
        .map_err(|_| "cannot start keeper alias read")?;
    prepare(&mut tx, &schema)?;
    if require_keeper {
        let present: bool = tx
            .query_one(
                "SELECT to_regclass('items') IS NOT NULL AND to_regclass('evidence') IS NOT NULL",
                &[],
            )
            .map_err(|_| "cannot inspect the keeper schema")?
            .get(0);
        if !present {
            return Err(format!(
                "schema {schema} is missing Keeper items or evidence"
            ));
        }
    }
    let pairs = stored(&mut tx, project)?;
    tx.commit().map_err(|_| "cannot finish keeper alias read")?;
    Aliases::from_pairs(pairs.iter().map(|(old, new)| (old, new)))
}

/// Compare the canonical forms of two recorded commits in the rewritten Git history.
pub(super) fn ancestor(
    env: &BTreeMap<String, String>,
    project: &str,
    repo: &Path,
    ancestor: &str,
    descendant: &str,
) -> Result<Value, String> {
    if ![ancestor, descendant]
        .iter()
        .all(|sha| is_oid(sha) && !is_zero(sha))
    {
        return Err("ancestry requires full lowercase commit SHAs".into());
    }
    let aliases = read(env, project, false)?;
    let old = aliases.required(ancestor)?;
    let new = aliases.required(descendant)?;
    let is_ancestor = is_ancestor(repo, Some(old), Some(new))?;
    Ok(json!({"project": project, "ancestor": old, "descendant": new, "is_ancestor": is_ancestor}))
}

/// Ask Git about surviving commit names. Removed commits cannot establish ancestry.
pub(crate) fn is_ancestor(
    repo: &Path,
    ancestor: Option<&str>,
    descendant: Option<&str>,
) -> Result<bool, String> {
    match (ancestor, descendant) {
        (Some(ancestor), Some(descendant)) => {
            crate::land::git::is_ancestor(repo, ancestor, descendant)
        }
        _ => Ok(false),
    }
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
