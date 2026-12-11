//! Create a cut's branch without overwriting even a dangling symbolic ref.
use super::git;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::Stdio;

/// Prepare a create-only transaction, check for a symref while Git holds the lock, and commit.
pub(super) fn create(repo: &Path, reference: &str, head: &str) -> Result<(), String> {
    let describe = |error: &dyn std::fmt::Display| format!("cut: publish {reference}: {error}");
    let mut child = git::command(repo, None)
        .args(["update-ref", "--no-deref", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| describe(&err))?;
    let mut input = child.stdin.take().expect("piped transaction input");
    let mut output = BufReader::new(child.stdout.take().expect("piped transaction output"));
    let result = (|| {
        write!(input, "start\ncreate {reference} {head}\nprepare\n")
            .map_err(|err| describe(&err))?;
        for expected in ["start: ok\n", "prepare: ok\n"] {
            let mut line = String::new();
            output.read_line(&mut line).map_err(|err| describe(&err))?;
            if line != expected {
                return Err(format!("cut: could not prepare creation of {reference}"));
            }
        }
        // Git's zero-OID check may treat a dangling symref as absent. The ref lock
        // now prevents another writer from changing the answer before commit.
        let symbolic = git::run(repo, None, &["symbolic-ref", "-q", reference])?;
        match symbolic.status.code() {
            Some(1) => input.write_all(b"commit\n").map_err(|err| describe(&err)),
            Some(0) => Err(format!("cut: {reference} already exists as a symbolic ref")),
            _ => Err(format!("cut: could not inspect {reference}")),
        }
    })();
    // EOF aborts a prepared transaction when no commit was sent.
    drop(input);
    let exit = child.wait_with_output().map_err(|err| describe(&err))?;
    if !exit.status.success() {
        return Err(describe(&String::from_utf8_lossy(&exit.stderr).trim()));
    }
    result
}
