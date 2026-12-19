//! Typed facts shared by a spec card and its rendered design input.
use crate::runner::download::sha256_bytes;
use saphyr::{LoadableYamlNode, Yaml};
use std::fmt::Write as _;
use std::path::Path;

const FORMAT: &str = "- spec format. typed-facts";

/// Render typed facts from the digest-bound card beside a migrated spec.
pub(super) fn render(root: &Path, spec: &Path, prose: String) -> Result<String, String> {
    if !check_prose(&prose)? {
        return Ok(prose);
    }

    let card_path = spec.with_extension("card.yaml");
    let card = card_path
        .canonicalize()
        .ok()
        .filter(|path| path.starts_with(root) && path.is_file())
        .and_then(|path| std::fs::read_to_string(path).ok())
        .ok_or("missing readable spec card")?;
    let digest = sha256_bytes(card.as_bytes());
    if !prose
        .lines()
        .any(|line| line.strip_prefix("- card SHA-256. ") == Some(&digest))
    {
        return Err("spec card SHA-256 does not match".into());
    }
    let yaml = Yaml::load_from_str(&card).map_err(|error| format!("invalid spec card: {error}"))?;
    let [card] = yaml.as_slice() else {
        return Err("spec card must contain one YAML document".into());
    };
    render_validated_card(prose, card)
}

/// Identify typed prose and require its scope, checks and approvals to live in the card.
pub(crate) fn check_prose(prose: &str) -> Result<bool, String> {
    if !prose.lines().any(|line| line == FORMAT) {
        return Ok(false);
    }
    if prose.lines().any(|line| {
        matches!(
            line,
            "## Scope" | "## Checks" | "## Open points for design approval"
        ) || ["- Scope.", "- Checks.", "- Checks and evidence."]
            .iter()
            .any(|prefix| line.starts_with(prefix))
    }) {
        return Err("move the prose Scope, Checks and approvals to typed card fields".into());
    }
    Ok(true)
}

/// Render typed design facts from an already digest-checked card.
pub(crate) fn render_validated_card(mut prose: String, card: &Yaml<'_>) -> Result<String, String> {
    let facts = card
        .as_mapping_get("spec_facts")
        .ok_or("missing spec_facts in spec card")?;
    for (key, heading) in [
        ("scope_exclusions", "Scope exclusions"),
        ("scope", "Scope"),
        ("decisions", "Decision context"),
        ("open_approvals", "Open points for design approval"),
    ] {
        writeln!(prose, "\n## {heading}\n").unwrap();
        for fact in sequence(facts, key)? {
            writeln!(prose, "- {}", single_line(fact).ok_or(key)?).unwrap();
        }
    }
    prose.push_str("\n## Additional verification\n\n");
    for check in sequence(facts, "verification")? {
        let label = check
            .as_mapping_get("label")
            .and_then(single_line)
            .ok_or("verification requires a label")?;
        write!(prose, "- {label}. ").unwrap();
        for part in sequence(check, "parts")? {
            append_verification_part(&mut prose, part)?;
        }
        prose.push('\n');
    }
    Ok(prose)
}

/// Return a named typed sequence, including an explicit empty sequence.
fn sequence<'a, 'card>(value: &'a Yaml<'card>, key: &str) -> Result<&'a [Yaml<'card>], String> {
    value
        .as_mapping_get(key)
        .and_then(Yaml::as_sequence)
        .map(Vec::as_slice)
        .ok_or_else(|| format!("spec card {key} must be a sequence"))
}

/// Require text with content that fits on one Markdown line.
fn single_line<'a>(value: &'a Yaml<'_>) -> Option<&'a str> {
    value
        .as_str()
        .filter(|text| !text.trim().is_empty() && !text.contains(['\r', '\n']))
}

/// Render a literal verification instruction or command, preserving punctuation and spacing.
fn append_verification_part(out: &mut String, part: &Yaml<'_>) -> Result<(), String> {
    let entry = part
        .as_mapping()
        .filter(|entry| entry.len() == 1)
        .ok_or("each verification part requires exactly one text or command field")?;
    let (key, value) = entry.iter().next().unwrap();
    let text = single_line(value).ok_or("invalid verification part")?;
    match key.as_str() {
        Some("text") => out.push_str(text),
        Some("command") if !text.contains('`') => write!(out, "`{text}`").unwrap(),
        _ => return Err("invalid verification part field or command".into()),
    }
    Ok(())
}
