//! Bounded transcript usage reads for the Claude context guard.

use serde_json::Value;
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    path::Path,
};

const TAIL_BYTES: u64 = 256 * 1024;
const FIELDS: [&str; 3] = [
    "input_tokens",
    "cache_read_input_tokens",
    "cache_creation_input_tokens",
];

/// Return the newest usable main-transcript fill from the bounded tail.
fn transcript_fill(path: &Path) -> Option<i128> {
    let mut file = File::open(path).ok()?;
    let size = file.metadata().ok()?.len();
    let tail_len = size.min(TAIL_BYTES);
    let offset = size - tail_len;
    file.seek(SeekFrom::Start(offset)).ok()?;
    let mut bytes = Vec::new();
    file.take(tail_len).read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let mut lines = text.split('\n');
    if offset > 0 {
        lines.next();
    }
    lines.rev().find_map(|line| {
        let record: Value = serde_json::from_str(line).ok()?;
        if record["type"] != "assistant" || record["isSidechain"] == true {
            return None;
        }
        let usage = record["message"]["usage"].as_object()?;
        FIELDS.iter().try_fold(0, |total, field| {
            let tokens = match usage.get(*field) {
                None => 0,
                Some(value) => value
                    .as_i64()
                    .map(i128::from)
                    .or_else(|| value.as_u64().map(i128::from))?,
            };
            Some(total + tokens)
        })
    })
}

/// Emit a JSON number or null for the hook's transcript query.
pub(crate) fn execute(args: &[String], out: &mut dyn Write) -> Result<(), String> {
    let [path] = args else {
        return Err("usage: pg-spawnd context-usage TRANSCRIPT".into());
    };
    serde_json::to_writer(out, &transcript_fill(Path::new(path))).map_err(|error| error.to_string())
}
