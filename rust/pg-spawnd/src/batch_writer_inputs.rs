//! Admission and prompt rendering for the files that travel with a writer brief.
use super::Item;
use pg_worker_core::{redact::redact, review_split::escape_payload};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
};

pub(super) type Manifest = BTreeMap<String, Entry>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Requirement {
    name: String,
    #[serde(default)]
    operator_owned: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Entry {
    payload: Payload,
    fixture: Option<Payload>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Payload {
    text: String,
    sha256: String,
}

impl Payload {
    /// Verify the supplied bytes and refuse empty or unsanitized text.
    fn check(&self, label: &str, name: &str) -> Result<(), String> {
        if self.text.trim().is_empty() || self.text.len() > 64 * 1024 {
            return Err(format!(
                "{label} for {name} must contain 1 to 65536 bytes of text"
            ));
        }
        let actual = format!("{:x}", Sha256::digest(self.text.as_bytes()));
        if self.sha256 != actual {
            return Err(format!("{label} hash mismatch for {name}"));
        }
        if redact(&self.text) != self.text
            || self
                .text
                .chars()
                .any(|ch| ch.is_control() && !matches!(ch, '\r' | '\n' | '\t'))
        {
            return Err(format!("{label} for {name} must be sanitized"));
        }
        Ok(())
    }

    /// Render the verified data in a fence that the supplied text cannot close.
    fn render(&self, brief: &mut String, label: &str, name: &str) {
        let content = escape_payload(self.text.as_bytes());
        writeln!(
            brief,
            "\n{label} {name} (SHA-256 {})\n```text\n{content}\n```",
            self.sha256
        )
        .expect("writing to a String is infallible");
    }
}

/// Match every declared input to verified manifest bytes before admission.
pub(super) fn check(items: &[Item], manifest: &Manifest) -> Result<(), String> {
    let mut used = BTreeSet::new();
    for item in items {
        let mut names = BTreeSet::new();
        for required in &item.required_inputs {
            let name = required.name.as_str();
            if !(1..=64).contains(&name.len())
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
                || !name.as_bytes()[0].is_ascii_alphanumeric()
            {
                return Err(format!(
                    "invalid required writer input name for {}",
                    item.key
                ));
            }
            if !names.insert(name) {
                return Err(format!(
                    "duplicate required writer input {name} for {}",
                    item.key
                ));
            }
            let entry = manifest
                .get(name)
                .ok_or_else(|| format!("missing required writer input {name}"))?;
            if required.operator_owned && entry.fixture.is_none() {
                return Err(format!("missing sanitized fixture for {name}"));
            }
            if used.insert(name) {
                entry.payload.check("writer input", name)?;
                if let Some(fixture) = &entry.fixture {
                    fixture.check("fixture", name)?;
                }
            }
        }
    }
    if used.len() != manifest.len() {
        return Err("required writer input manifest contains an undeclared entry".into());
    }
    Ok(())
}

/// Attach only the input data declared by this item after validation.
pub(super) fn render(brief: &mut String, item: &Item, manifest: &Manifest) {
    for required in &item.required_inputs {
        let name = &required.name;
        let entry = &manifest[name];
        entry.payload.render(brief, "Required writer input", name);
        if let Some(fixture) = &entry.fixture {
            fixture.render(brief, "Sanitized test fixture", name);
        }
    }
}
