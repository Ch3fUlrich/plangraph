//! One Claude auto-memory file to one typed import candidate.
//!
//! The file text is kept whole as the fact content (frontmatter and body), so an
//! import loses nothing; only the slug, kind and hash are derived from it.
use sha2::{Digest, Sha256};

/// Larger files are retained-blocked: recall reads every record of a project in
/// one response capped at 1 MiB, so one oversized fact would hide all others.
pub const MAX_FILE_BYTES: usize = 256 * 1024;
/// The Claude index file lists the facts; it is not a fact itself.
pub const INDEX_FILE: &str = "MEMORY.md";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryFile {
    pub slug: String,
    pub kind: &'static str,
    pub content: String,
    pub hash: String,
    pub description: Option<String>,
}

/// Why a file is retained-blocked before any network call. Payload-free.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileBlock {
    TooLarge,
    NotUtf8,
    MissingFrontmatter,
    MalformedFrontmatter,
    MissingType,
    UnknownType,
}

/// Claude memory type to V1 kind. The plan names Component for `reference`, but
/// the D-4743 contract validates only these four kinds, so references become
/// Conventions (a named pointer with its text as the example).
pub fn kind_of(claude_type: &str) -> Option<&'static str> {
    match claude_type {
        "user" => Some("Preference"),
        "feedback" => Some("Rule"),
        "project" => Some("Decision"),
        "reference" => Some("Convention"),
        _ => None,
    }
}

/// sha256 of the bytes, one letter `a`-`p` per nibble. Hex would not survive:
/// worker-core redaction treats a run of 32+ hex digits (and a 40+ character
/// run mixing letters and digits) as a secret, so validation would refuse it.
pub fn content_hash(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .flat_map(|b| [b >> 4, b & 15])
        .map(|n| char::from(b'a' + n))
        .collect()
}

/// Lowercase ASCII letters and digits; every other run of characters is one dash.
pub fn slugify(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_end_matches('-').to_owned()
}

fn unquote(value: &str) -> String {
    let v = value.trim();
    let quoted = v.len() >= 2
        && ((v.starts_with('"') && v.ends_with('"')) || (v.starts_with('\'') && v.ends_with('\'')));
    if quoted { &v[1..v.len() - 1] } else { v }.to_owned()
}

/// A scalar the hand parser accepts: quoted text closes with its own quote,
/// flow collections close, and an unquoted value does not contain a nested
/// `key: value` pair. Anything else is YAML the parser would silently misread.
fn valid_value(value: &str) -> bool {
    let value = value.trim();
    match value.chars().next() {
        None => true,
        Some(quote @ ('"' | '\'')) => value.len() >= 2 && value.ends_with(quote),
        Some('[') => value.ends_with(']'),
        Some('{') => value.ends_with('}'),
        Some(_) => !value.contains(": "),
    }
}

/// Top-level and `metadata:`-nested `key: value` pairs of the frontmatter.
/// A duplicate key or a value the grammar cannot read is malformed, never the
/// first value silently winning.
fn frontmatter(text: &str) -> Result<Vec<(String, String)>, FileBlock> {
    let mut lines = text.lines();
    if lines.next().map(str::trim_end) != Some("---") {
        return Err(FileBlock::MissingFrontmatter);
    }
    let mut pairs: Vec<(String, String)> = Vec::new();
    let mut parent = String::new();
    for line in lines {
        if line.trim_end() == "---" {
            return Ok(pairs);
        }
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        if line.starts_with('\t') {
            return Err(FileBlock::MalformedFrontmatter);
        }
        let indented = line.starts_with(' ');
        if indented && parent.is_empty() {
            return Err(FileBlock::MalformedFrontmatter);
        }
        match line.trim().split_once(':') {
            Some((key, value)) if !key.contains(' ') || indented => {
                let key = key.trim();
                if key.is_empty() || !valid_value(value) {
                    return Err(FileBlock::MalformedFrontmatter);
                }
                let full = if !indented {
                    parent = key.to_owned();
                    key.to_owned()
                } else if parent == "metadata" {
                    format!("metadata.{key}")
                } else {
                    continue;
                };
                if pairs.iter().any(|(existing, _)| existing == &full) {
                    return Err(FileBlock::MalformedFrontmatter);
                }
                pairs.push((full, unquote(value)));
            }
            // Continuations of folded values and list items stay with their key.
            _ if indented || line.starts_with("- ") => {}
            _ => return Err(FileBlock::MalformedFrontmatter),
        }
    }
    Err(FileBlock::MalformedFrontmatter)
}

/// Parse one memory file. `name` is the file name inside the memory directory.
pub fn parse(name: &str, bytes: &[u8]) -> Result<MemoryFile, FileBlock> {
    if bytes.len() > MAX_FILE_BYTES {
        return Err(FileBlock::TooLarge);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| FileBlock::NotUtf8)?;
    let pairs = frontmatter(text)?;
    let get = |key: &str| {
        pairs
            .iter()
            .find(|(k, v)| k == key && !v.is_empty())
            .map(|(_, v)| v.clone())
    };
    // One declaration, whether top-level or under `metadata:`; two is malformed.
    let types = pairs
        .iter()
        .filter(|(k, v)| (k == "type" || k == "metadata.type") && !v.is_empty())
        .count();
    if types > 1 {
        return Err(FileBlock::MalformedFrontmatter);
    }
    let claude_type = get("type")
        .or_else(|| get("metadata.type"))
        .ok_or(FileBlock::MissingType)?;
    let kind = kind_of(&claude_type).ok_or(FileBlock::UnknownType)?;
    let hash = content_hash(bytes);
    let stem = name.strip_suffix(".md").unwrap_or(name);
    let slug = match slugify(stem) {
        s if s.is_empty() => format!("memory-{}", &hash[..8]),
        s => s,
    };
    Ok(MemoryFile {
        slug,
        kind,
        content: text.to_owned(),
        hash,
        description: get("description"),
    })
}

#[cfg(test)]
#[path = "memory_file_tests.rs"]
mod tests;
