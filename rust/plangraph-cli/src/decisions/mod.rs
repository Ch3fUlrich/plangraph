//! The in-repo decisions ledger (`decisions/`): scrub text for it, check it, add log rows.
//!
//! `plangraph decisions scrub [--rules F] [--words F] [--map F] [--commits F] SRC DEST...`
//!   writes each SRC scrubbed to DEST; the private inputs never enter the repository.
//! `plangraph decisions check [DIR]` lists `path:line` of every line the public scrub would
//!   change (default: the ledger of this checkout); exit 1 when there is one.
//! `plangraph decisions insert-rows ROWS_FILE [--log FILE]` puts D-rows under the log header.
//!
//! Paths come from `pg_worker_core::decisions_paths` (one configured directory).
pub mod detect;
pub mod ledger;
pub mod scrub;

#[cfg(test)]
#[path = "scrub_tests.rs"]
mod scrub_tests;

use pg_worker_core::decisions_paths;
use std::path::{Path, PathBuf};

/// The working-tree path of the decisions log of the checkout around the current directory.
pub fn log_path() -> PathBuf {
    decisions_paths::file(&repo_root(), decisions_paths::LOG)
}

fn repo_root() -> PathBuf {
    std::process::Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| PathBuf::from(String::from_utf8_lossy(&o.stdout).trim()))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Insert `rows` into the log at `log`, scrubbed with the private inputs of the pre-push scan
/// (`scrub::Rules::for_rows`); prints the D-ids the scrubber changed.
pub fn insert_into(log: &Path, rows: &str) -> Result<(), String> {
    let text = std::fs::read_to_string(log).map_err(|e| format!("{}: {e}", log.display()))?;
    let rules = scrub::Rules::for_rows()?;
    let (out, changed) = ledger::insert_rows(&text, rows, &rules)?;
    crate::atomic::write(log, out.as_bytes()).map_err(|e| format!("{}: {e}", log.display()))?;
    for id in changed {
        eprintln!("decisions: {id} was scrubbed for the public scan");
    }
    Ok(())
}

/// `path:line` of every line in the files under `dir` that the public scrub would change.
pub fn check_dir(dir: &Path) -> Result<Vec<String>, String> {
    let rules = scrub::Rules::check();
    let mut files = Vec::new();
    collect(dir, &mut files).map_err(|e| format!("{}: {e}", dir.display()))?;
    files.sort();
    let mut hits = Vec::new();
    for file in files {
        let Ok(text) = std::fs::read_to_string(&file) else {
            hits.push(format!("{}: not UTF-8 text", file.display()));
            continue;
        };
        for line in scrub::changed_lines(&text, &rules) {
            hits.push(format!("{}:{line}", file.display()));
        }
    }
    Ok(hits)
}

fn collect(dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            collect(&path, out)?;
        } else {
            out.push(path);
        }
    }
    Ok(())
}

fn flag<'a>(args: &mut Vec<&'a str>, name: &str) -> Result<Option<&'a str>, String> {
    let Some(i) = args.iter().position(|a| *a == name) else {
        return Ok(None);
    };
    let value = args
        .get(i + 1)
        .copied()
        .ok_or(format!("{name} needs a value"))?;
    args.drain(i..=i + 1);
    Ok(Some(value))
}

fn run_inner(args: &[String]) -> Result<i32, String> {
    let mut rest: Vec<&str> = args.iter().map(String::as_str).collect();
    let verb = if rest.is_empty() { "" } else { rest.remove(0) };
    match verb {
        "scrub" => {
            let rules = flag(&mut rest, "--rules")?.map(Path::new);
            let words = flag(&mut rest, "--words")?.map(Path::new);
            let map = flag(&mut rest, "--map")?.map(Path::new);
            let commits = flag(&mut rest, "--commits")?.map(Path::new);
            if rest.is_empty() || !rest.len().is_multiple_of(2) {
                return Err("scrub needs SRC DEST pairs".into());
            }
            let rules = scrub::Rules::load(rules, words, map, commits)?;
            for pair in rest.chunks(2) {
                let text =
                    std::fs::read_to_string(pair[0]).map_err(|e| format!("{}: {e}", pair[0]))?;
                let dest = Path::new(pair[1]);
                if let Some(parent) = dest.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                }
                std::fs::write(dest, scrub::scrub(&text, &rules))
                    .map_err(|e| format!("{}: {e}", pair[1]))?;
            }
            Ok(0)
        }
        "check" => {
            let dir = match rest.as_slice() {
                [] => decisions_paths::dir(&repo_root()),
                [dir] => PathBuf::from(dir),
                _ => return Err("check takes at most one directory".into()),
            };
            let hits = check_dir(&dir)?;
            for hit in &hits {
                println!("{hit}: the public scrub would change this line");
            }
            Ok(i32::from(!hits.is_empty()))
        }
        "insert-rows" => {
            let log = flag(&mut rest, "--log")?
                .map(PathBuf::from)
                .unwrap_or_else(log_path);
            let [rows] = rest.as_slice() else {
                return Err("insert-rows needs one ROWS_FILE".into());
            };
            let rows = std::fs::read_to_string(rows).map_err(|e| format!("{rows}: {e}"))?;
            insert_into(&log, &rows)?;
            Ok(0)
        }
        _ => Err("usage: plangraph decisions scrub|check|insert-rows ...".into()),
    }
}

/// `plangraph decisions ...`; exit 2 on a usage or input error.
pub fn run(args: &[String]) -> i32 {
    match run_inner(args) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("plangraph decisions: {e}");
            2
        }
    }
}
