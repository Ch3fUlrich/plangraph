//! Report credential-prefix matches without emitting credential or transcript bytes.

use serde::Serialize;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

const PREFIX: usize = 12;

#[derive(Serialize)]
struct Alert<'a> {
    file: &'a str,
    session: &'a str,
}

/// Accept identifiers that can be safely carried in routing alerts.
fn name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
}

/// Read only the prefix of each regular key or token file in the supplied directory.
fn patterns(config: &Path, diagnostic: &mut impl Write) -> io::Result<Vec<(String, Vec<u8>)>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(config)? {
        let entry = entry?;
        let file = entry.file_name();
        let Some(file) = file.to_str().filter(|file| name(file)) else {
            continue;
        };
        if !(file.ends_with(".key") || file.ends_with(".token")) {
            continue;
        }
        let mut prefix = Vec::new();
        let read = entry.file_type().and_then(|kind| {
            if kind.is_file() {
                File::open(entry.path())?
                    .take(PREFIX as u64)
                    .read_to_end(&mut prefix)?;
            }
            Ok(())
        });
        if read.is_err() {
            writeln!(
                diagnostic,
                "secret-watchdog: skipped unreadable credential {file}"
            )?;
            continue;
        }
        prefix.truncate(
            prefix
                .iter()
                .position(u8::is_ascii_whitespace)
                .unwrap_or(prefix.len()),
        );
        if !prefix.is_empty() {
            found.push((file.to_owned(), prefix));
        }
    }
    found.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    Ok(found)
}

/// Scan the transcript from a byte cursor, retaining enough overlap to detect split prefixes.
fn scan(
    config: &Path,
    transcript: &Path,
    session: &str,
    offset: u64,
    mut out: impl Write,
    diagnostic: &mut impl Write,
) -> io::Result<()> {
    let mut patterns = patterns(config, diagnostic)?;
    let mut transcript = File::open(transcript)?;
    let end = transcript.metadata()?.len();
    if offset > end {
        return Err(io::Error::other("invalid cursor"));
    }
    let start = offset.saturating_sub(PREFIX as u64 - 1);
    transcript.seek(SeekFrom::Start(start))?;
    let mut input = transcript.take(end - start);
    let mut buffer = [0; 8192];
    let mut overlap = 0;
    let mut base = start;
    while !patterns.is_empty() {
        let n = input.read(&mut buffer[overlap..])?;
        if n == 0 {
            break;
        }
        let bytes = &buffer[..overlap + n];
        let mut index = 0;
        while index < patterns.len() {
            let (file, prefix) = &patterns[index];
            if bytes
                .windows(prefix.len())
                .enumerate()
                .any(|(i, window)| base + (i + prefix.len()) as u64 > offset && window == prefix)
            {
                serde_json::to_writer(&mut out, &Alert { file, session })?;
                writeln!(out)?;
                patterns.remove(index);
            } else {
                index += 1;
            }
        }
        let keep = bytes.len().min(PREFIX - 1);
        let next = bytes.len() - keep;
        buffer.copy_within(next..next + keep, 0);
        base += next as u64;
        overlap = keep;
    }
    Ok(())
}

/// Emit one JSON alert per matched file. The caller supplies the session and transcript cursor.
pub fn run(args: &[OsString], out: impl Write, mut diagnostic: impl Write) -> i32 {
    if let [config, transcript, session, offset] = args {
        if let (Some(session), Some(offset)) = (
            session.to_str().filter(|session| name(session)),
            offset.to_str().and_then(|offset| offset.parse().ok()),
        ) {
            if scan(
                Path::new(config),
                Path::new(transcript),
                session,
                offset,
                out,
                &mut diagnostic,
            )
            .is_ok()
            {
                return 0;
            }
            // Underlying errors can contain data from the monitored paths.
            let _ = writeln!(diagnostic, "secret-watchdog: scan failed");
            return 1;
        }
    }
    let _ = writeln!(
        diagnostic,
        "usage: pg-hook secret-watchdog CONFIG_DIR TRANSCRIPT SESSION BYTE_OFFSET"
    );
    2
}
