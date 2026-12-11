//! A stand-in for `docker run postgres:17 <tool> ...` used by the CLI tests. It logs the
//! arguments, emulates the few tools the backup calls, and leaks `PGPASSWORD` into
//! stderr when told to, the way a real client error message could.

use std::io::Write;

const FIRST_DECISION: &str = "D-9001\tfixture ruling\\nsecond line\t[\"demo:A\"]";
const SECOND_DECISION: &str = "D-9002\tanother fixture ruling\t[]";

/// Print a decision table as the plain COPY output of pg_dump or pg_restore.
fn decision_copy(rows: &[&str]) {
    print!(
        "COPY keeper.decisions (id, text, closes) FROM stdin;\n{}\n\\.\n",
        rows.join("\n")
    );
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Ok(path) = std::env::var("FAKE_DOCKER_LOG") {
        let mut log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap();
        writeln!(log, "{}", args.join(" ")).unwrap();
    }
    let at = args.iter().position(|a| a == "postgres:17").expect("image") + 1;
    let tool = &args[at..];
    // The archive named by a `pg_restore` call is read through the `-v dir:/backup:ro` mount.
    let archive = args.windows(2).find(|w| w[0] == "-v").and_then(|w| {
        let dir = w[1].split(':').next()?;
        let file = tool_file(&args)?;
        std::fs::read(std::path::Path::new(dir).join(file.strip_prefix("/backup/")?)).ok()
    });
    let sql = tool
        .iter()
        .skip_while(|a| *a != "-c")
        .nth(1)
        .cloned()
        .unwrap_or_default();
    // Tables of the live schema (and of the archive and scratch database unless told).
    let live_tables: usize = std::env::var("FAKE_DOCKER_TABLES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(43);
    let archive_tables: usize = std::env::var("FAKE_DOCKER_ARCHIVE_TABLES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(live_tables);
    let fail = |what: &str| -> ! {
        eprintln!(
            "{what} (password {})",
            std::env::var("PGPASSWORD").unwrap_or_default()
        );
        std::process::exit(1);
    };
    match tool[0].as_str() {
        "pg_dump"
            if tool
                .windows(2)
                .any(|pair| pair == ["--table", "\"keeper\".decisions"]) =>
        {
            match std::env::var("FAKE_DOCKER_DECISIONS").as_deref() {
                Ok("changed") => decision_copy(&[SECOND_DECISION, "D-9001\tchanged ruling\t[]"]),
                Ok("missing") => decision_copy(&[FIRST_DECISION]),
                Ok("extra") => {
                    decision_copy(&[FIRST_DECISION, SECOND_DECISION, "D-9003\textra\t[]"])
                }
                _ => decision_copy(&[SECOND_DECISION, FIRST_DECISION]),
            }
        }
        "pg_dump" => print!(
            "PGDMP seq={}",
            std::env::var("FAKE_DOCKER_SEQ").unwrap_or_else(|_| "19200".into())
        ),
        "pg_restore" if !archive.as_deref().is_some_and(|a| a.starts_with(b"PGDMP")) => {
            fail("pg_restore: input file does not appear to be a valid archive")
        }
        "pg_restore" if tool.contains(&"-l".to_owned()) => {
            for i in 0..archive_tables {
                println!("{}; 1259 {} TABLE keeper t{i} keeper", 200 + i, 16000 + i);
                println!("{}; 0 {} TABLE DATA keeper t{i} keeper", 300 + i, 16000 + i);
            }
        }
        "pg_restore" if tool.windows(2).any(|pair| pair == ["--table", "decisions"]) => {
            decision_copy(&[FIRST_DECISION, SECOND_DECISION]);
        }
        "pg_restore" => {
            let text = String::from_utf8_lossy(archive.as_deref().unwrap_or_default()).into_owned();
            let seq = text.split("seq=").nth(1).unwrap_or("0").trim().to_owned();
            if tool.iter().any(|arg| arg == "--data-only") {
                print!(
                    "COPY keeper.events (payload, seq) FROM stdin;\nrow\t{seq}\nother\t1\n\\.\n"
                );
            } else {
                std::fs::write(scratch_state_path(), format!("{archive_tables}|{seq}\n")).unwrap();
            }
        }
        "psql" if sql.starts_with("CREATE DATABASE") => {
            if std::env::var("FAKE_DOCKER_COLLIDE").is_ok() {
                fail("database already exists");
            }
        }
        "psql" if sql.starts_with("DROP DATABASE") => {
            let _ = std::fs::remove_file(scratch_state_path());
        }
        "psql" if sql.contains("pg_tables") => {
            match std::fs::read_to_string(scratch_state_path()) {
                Ok(state) => print!("{state}"),
                Err(_) => fail("scratch database holds no keeper schema"),
            }
        }
        "psql" if sql.contains("information_schema.tables") && sql.contains("max(seq)") => {
            println!(
                "{}|{live_tables}",
                std::env::var("FAKE_DOCKER_SEQ").unwrap_or_else(|_| "19200".into())
            )
        }
        other => fail(&format!("unexpected tool {other}")),
    }
}

fn tool_file(args: &[String]) -> Option<&String> {
    args.iter().rev().find(|a| a.starts_with("/backup/"))
}

fn scratch_state_path() -> String {
    format!(
        "{}.scratch",
        std::env::var("FAKE_DOCKER_LOG").unwrap_or_else(|_| "/tmp/fake-docker".into())
    )
}
