//! Read a spec set once, then use its validated packet in each brief.

use super::{full_sha, key_parts, relative_path, rows, safe_stem, start};
use crate::batch_size::spec_facts;
use crate::runner::download::sha256_bytes;
use saphyr::{LoadableYamlNode, Yaml};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Render all roles after validating the bytes they share.
pub(super) fn render(key: &str, args: &[String]) -> Result<Value, String> {
    let (project, id) = if key.contains(':') {
        let (project, id) = key_parts(key)?;
        (Some(project), id)
    } else if safe_stem(key) {
        (None, key)
    } else {
        return Err("item key cannot name a spec set".into());
    };
    let run = RunValues::parse(args)?;
    let root = Path::new("docs/specs")
        .canonicalize()
        .map_err(|e| format!("docs/specs: {e}"))?;
    let checkout = std::env::current_dir()
        .and_then(|path| path.canonicalize())
        .map_err(|e| format!("spec checkout: {e}"))?;
    if !root.starts_with(checkout) {
        return Err("spec directory leaves the current repository".into());
    }
    let spec_path = root.join(format!("{id}.md"));
    let spec = read(&root, &spec_path)?;
    let tree = read(&root, &root.join(format!("{id}.tree.tsv")))?;
    let card = read(&root, &root.join(format!("{id}.card.yaml")))?;
    let digests = json!({
        "spec": sha256_bytes(spec.as_bytes()),
        "card": sha256_bytes(card.as_bytes()),
        "tree": sha256_bytes(tree.as_bytes())
    });
    let heading = format!("# {id}");
    if spec.lines().next() != Some(heading.as_str()) {
        return Err(format!("{id}: Markdown heading must name the item"));
    }
    let source = header(&spec, "plan_source")?;
    if !source
        .split(|c: char| !c.is_ascii_hexdigit())
        .any(|part| part.len() == 64)
    {
        return Err("plan_source: missing SHA-256".into());
    }
    let base = header(&spec, "base commit")?;
    if !full_sha(base) {
        return Err("base commit: expected full Git object ID".into());
    }
    header(&spec, "evidence_after_deploy")?;
    for (field, value) in [
        ("card SHA-256", &digests["card"]),
        ("tree SHA-256", &digests["tree"]),
    ] {
        if header(&spec, field)? != value.as_str().unwrap() {
            return Err(format!("{field}: digest mismatch"));
        }
    }
    let ids = rows::validate(&spec)?;
    let yaml = Yaml::load_from_str(&card).map_err(|e| format!("card: {e}"))?;
    let [card_doc] = yaml.as_slice() else {
        return Err("card: expected one YAML document".into());
    };
    validate_scope(id, project, &tree, card_doc, &ids)?;
    let suffix = run.suffix(base)?;
    let design = if spec_facts::check_prose(&spec)? {
        spec_facts::render_validated_card(spec, card_doc)?
    } else {
        spec
    };
    let packet = format!(
        "## Item packet {id}\n\nSpec SHA-256 {}\n\n{}\n\n### Tree\n\n{}\n### Card\n\n{}\n",
        digests["spec"].as_str().unwrap(),
        design.trim_end(),
        fenced("tsv", &tree),
        fenced("yaml", &card),
    );
    Ok(json!({
        "key": key, "digests": digests, "item_packet": packet,
        "writer": format!("# Writer brief\n\n{packet}{suffix}"),
        "review": format!("# Review brief\n\n{packet}{suffix}"),
        "fix_round": format!("# Fix-round brief\n\n{packet}{suffix}"),
    }))
}

/// Require one file within the spec directory, including after symlink resolution.
fn read(root: &Path, path: &Path) -> Result<String, String> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let canonical = path.canonicalize().map_err(|e| format!("{name}: {e}"))?;
    if !canonical.starts_with(root) || !canonical.is_file() {
        return Err(format!("{name}: expected a file within docs/specs"));
    }
    std::fs::read_to_string(canonical).map_err(|e| format!("{name}: {e}"))
}

/// Require a single nonempty header value for a canonical field.
fn header<'a>(spec: &'a str, label: &str) -> Result<&'a str, String> {
    let prefix = format!("- {label}. ");
    let mut values = spec
        .lines()
        .filter_map(|line| line.strip_prefix(&prefix))
        .map(str::trim);
    let value = values
        .next()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("{label}: missing header"))?;
    if values.next().is_some() {
        return Err(format!("{label}: duplicate header"));
    }
    Ok(value)
}

/// Preserve raw tree and card bytes in a Markdown fence that cannot close mid-file.
fn fenced(language: &str, input: &str) -> String {
    let count = 3 + input
        .split(|c| c != '`')
        .map(str::len)
        .max()
        .unwrap_or_default();
    let fence = "`".repeat(count);
    let newline = if input.ends_with('\n') { "" } else { "\n" };
    format!("{fence}{language}\n{input}{newline}{fence}\n")
}

/// Ensure both scope sources agree and all tree row references are valid.
fn validate_scope(
    id: &str,
    project: Option<&str>,
    tree: &str,
    card: &Yaml<'_>,
    ids: &BTreeSet<&str>,
) -> Result<(), String> {
    let owner = card
        .as_mapping_get("project")
        .and_then(Yaml::as_str)
        .filter(|owner| !owner.is_empty())
        .ok_or("card project: missing")?;
    if let Some(project) = project.filter(|project| *project != owner) {
        return Err(format!("card project: expected {project}, found {owner}"));
    }
    let facts = card
        .as_mapping_get("cards")
        .and_then(|cards| cards.as_mapping_get(id))
        .ok_or_else(|| format!("card: missing {id}"))?;
    for field in ["outcome", "check_cmd"] {
        if !facts
            .as_mapping_get(field)
            .and_then(Yaml::as_str)
            .is_some_and(|value| !value.trim().is_empty())
        {
            return Err(format!("card {id}.{field}: missing text"));
        }
    }
    let mut lines = tree.lines();
    if lines.next() != Some("path\tdisposition\trequired\trow IDs\tlabel") {
        return Err("tree row 1: invalid header".into());
    }
    let mut paths = BTreeSet::new();
    for (index, line) in lines.enumerate() {
        let columns: Vec<_> = line.split('\t').collect();
        let row = index + 2;
        let [path, disposition, required, links, label] = columns.as_slice() else {
            return Err(format!("tree row {row}: expected five columns"));
        };
        if !relative_path(path.strip_suffix('/').unwrap_or(path))
            || !matches!(*disposition, "read" | "write" | "caller" | "sibling")
            || !matches!(*required, "yes" | "no")
            || label.trim().is_empty()
            || links.trim().is_empty()
        {
            return Err(format!(
                "tree row {row} ({path}): invalid value or missing row IDs"
            ));
        }
        if !paths.insert((*disposition, *path)) {
            return Err(format!(
                "tree row {row} ({path}): duplicate {disposition} path"
            ));
        }
        for entry in links.split_whitespace() {
            if !ids.contains(entry) {
                return Err(format!("tree row {row} ({path}): dangling link {entry}"));
            }
        }
    }
    for (field, disposition) in [("write_set", "write"), ("read_set", "read")] {
        let scope = facts
            .as_mapping_get(field)
            .and_then(Yaml::as_sequence)
            .ok_or_else(|| format!("card {id}.{field}: expected sequence"))?;
        let mut declared = BTreeSet::new();
        for entry in scope {
            let path = entry
                .as_str()
                .filter(|path| relative_path(path.strip_suffix('/').unwrap_or(path)))
                .ok_or_else(|| format!("card {id}.{field}: invalid path"))?;
            if !declared.insert(path) {
                return Err(format!("card {id}.{field}: duplicate path {path}"));
            }
            let covered = paths
                .iter()
                .any(|(kind, tree)| *kind == disposition && covers(path, tree));
            if !covered {
                return Err(format!("card {id}.{field} ({path}): no matching tree row"));
            }
        }
        if disposition == "write" && declared.is_empty() {
            return Err(format!("card {id}.{field}: missing files"));
        }
        for (_, path) in paths.iter().filter(|(kind, _)| *kind == disposition) {
            if !declared.iter().any(|scope| covers(scope, path)) {
                return Err(format!(
                    "tree {disposition} row {path}: outside card {id}.{field}"
                ));
            }
        }
    }
    Ok(())
}

/// Treat a card folder as covering its descendants and a file as an exact path.
fn covers(scope: &str, path: &str) -> bool {
    scope == path || (scope.ends_with('/') && path.starts_with(scope))
}

#[derive(Default)]
struct RunValues {
    head: Option<String>,
    round: Option<u32>,
    findings: Option<PathBuf>,
}

impl RunValues {
    /// Parse optional run metadata without letting it affect the item packet.
    fn parse(args: &[String]) -> Result<Self, String> {
        let mut options = Self::default();
        let (pairs, remainder) = args.as_chunks::<2>();
        if !remainder.is_empty() {
            return Err("spec render option requires a value".into());
        }
        for pair in pairs {
            match pair[0].as_str() {
                "--head" if options.head.is_none() && full_sha(&pair[1]) => {
                    options.head = Some(pair[1].clone())
                }
                "--round" if options.round.is_none() => {
                    options.round = Some(
                        pair[1]
                            .parse::<std::num::NonZeroU32>()
                            .map_err(|_| "--round requires a positive integer")?
                            .get(),
                    );
                }
                "--findings" if options.findings.is_none() => {
                    options.findings = Some(pair[1].clone().into())
                }
                flag => return Err(format!("invalid or duplicate spec render option {flag}")),
            }
        }
        Ok(options)
    }

    /// Render the run metadata after the packet in every brief.
    fn suffix(&self, base: &str) -> Result<String, String> {
        let findings = self
            .findings
            .as_ref()
            .map(std::fs::read_to_string)
            .transpose()
            .map_err(|e| format!("read findings: {e}"))?;
        let head = match &self.head {
            Some(head) => head.clone(),
            None => start::base_commit()?,
        };
        Ok(format!(
            "## Run values\n\nBASE: {base}\nHEAD: {}\nROUND: {}\n\n## Findings\n\n{}\n",
            head,
            self.round.unwrap_or(1),
            findings.as_deref().unwrap_or("").trim_end()
        ))
    }
}
