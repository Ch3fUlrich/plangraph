//! Start the three spec files from structured facts in a plan entry.

use crate::runner::download::sha256_bytes;
use saphyr::{LoadableYamlNode, Yaml};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::Path;
use std::process::Command;

/// Read one plan item, produce its spec set and return the two Keeper references.
pub(super) fn start(key: &str, plan_root: &Path, plan_path: &str) -> Result<Value, String> {
    let (project, id) = super::key_parts(key)?;
    if !super::relative_path(plan_path) || plan_path.contains('#') {
        return Err("plan path must be repository-relative and contain no fragment".into());
    }
    let root = plan_root
        .canonicalize()
        .map_err(|e| format!("plan root: {e}"))?;
    let path = root
        .join(plan_path)
        .canonicalize()
        .map_err(|e| format!("plan file: {e}"))?;
    if !path.starts_with(&root) {
        return Err("plan file leaves the plan repository".into());
    }
    let plan = std::fs::read_to_string(path).map_err(|e| format!("read plan: {e}"))?;
    let docs = Yaml::load_from_str(&plan).map_err(|e| format!("plan YAML: {e}"))?;
    let [doc] = docs.as_slice() else {
        return Err("plan must contain one YAML document".into());
    };
    let items = sequence(doc, "items")?.ok_or("plan lacks items")?;
    let mut matches = items.iter().filter(|item| {
        field(item, "id") == Some(id) && field(item, "project").is_none_or(|name| name == project)
    });
    let item = matches.next().ok_or_else(|| format!("plan lacks {key}"))?;
    if matches.next().is_some() {
        return Err(format!("plan repeats {key}"));
    }
    let source = format!("{plan_path}#{id}");
    let base = base_commit()?;
    let [spec, tree, card] = generate(
        item,
        project,
        id,
        &source,
        &sha256_bytes(plan.as_bytes()),
        &base,
    )?;
    let dir = Path::new("docs/specs");
    std::fs::create_dir_all(dir).map_err(|e| format!("create spec directory: {e}"))?;
    let root = std::env::current_dir()
        .and_then(|path| path.canonicalize())
        .map_err(|e| format!("spec repository: {e}"))?;
    if !dir.canonicalize().is_ok_and(|dir| dir.starts_with(root)) {
        return Err("spec directory leaves the current repository".into());
    }
    let design_ref = format!("docs/specs/{id}.md");
    publish(
        dir,
        id,
        [("md", spec), ("tree.tsv", tree), ("card.yaml", card)],
    )?;
    Ok(json!({"key": key, "design_ref": design_ref, "plan_source": source}))
}

/// Resolve the implementation base from the current checkout.
pub(super) fn base_commit() -> Result<String, String> {
    let output = Command::new("git")
        .args(["rev-parse", "--verify", "HEAD^{commit}"])
        .output()
        .map_err(|e| format!("resolve spec base: {e}"))?;
    let base = String::from_utf8_lossy(&output.stdout);
    if !output.status.success() || !super::full_sha(base.trim()) {
        return Err("resolve spec base: current checkout must have a commit".into());
    }
    Ok(base.trim().into())
}

/// Read optional sequences without treating malformed input as missing design.
fn sequence<'a, 'y>(item: &'a Yaml<'y>, name: &str) -> Result<Option<&'a [Yaml<'y>]>, String> {
    item.as_mapping_get(name)
        .map(|value| {
            value
                .as_sequence()
                .map(Vec::as_slice)
                .ok_or_else(|| format!("plan {name} must be a sequence"))
        })
        .transpose()
}

/// Require nonempty, single-line text for generated rows.
fn field<'a>(item: &'a Yaml<'_>, name: &str) -> Option<&'a str> {
    item.as_mapping_get(name)
        .and_then(Yaml::as_str)
        .filter(|value| !value.trim().is_empty() && !value.chars().any(char::is_control))
}

/// Generate the canonical card and tree before hashing them into the spec header.
fn generate(
    item: &Yaml<'_>,
    project: &str,
    id: &str,
    source: &str,
    digest: &str,
    base: &str,
) -> Result<[String; 3], String> {
    let title = field(item, "title").ok_or("plan item requires a single-line title")?;
    let checks = sequence(item, "checks")?.unwrap_or_default();
    let files = sequence(item, "files")?.unwrap_or_default();
    let open_scope = files.is_empty();
    let open_checks = checks.is_empty();
    let mut paths = BTreeSet::new();
    for file in files {
        let path = file
            .as_str()
            .filter(|path| super::relative_path(path))
            .ok_or("plan files must be repository-relative paths")?;
        if !paths.insert(path) {
            return Err(format!("plan repeats file {path}"));
        }
    }
    let mut entries = String::new();
    let mut acceptance =
        String::from("| Row | Entry | Observable result | Evidence |\n| --- | --- | --- | --- |\n");
    let mut tests = String::new();
    let mut commands = Vec::new();
    for (index, check) in checks.iter().enumerate() {
        let n = index + 1;
        let get =
            |name| field(check, name).ok_or_else(|| format!("plan check {n} requires {name}"));
        let (entry, result, test, command) =
            (get("entry")?, get("result")?, get("test")?, get("command")?);
        if !super::rows::valid_test(test) {
            return Err(format!("plan check {n}: malformed test id {test}"));
        }
        if [entry, result, test]
            .iter()
            .any(|field| field.contains('|'))
        {
            return Err(format!("plan check {n} contains a table delimiter"));
        }
        writeln!(entries, "- E{n}. {entry}").unwrap();
        writeln!(acceptance, "| B{n} | E{n} | {result} | X{n} |").unwrap();
        writeln!(
            tests,
            "- X{n}. E{n}, changed. {test}. Asserts B{n}'s observable result."
        )
        .unwrap();
        commands.push(command);
    }
    let entry_ids = (1..=checks.len())
        .map(|n| format!("E{n}"))
        .collect::<Vec<_>>()
        .join(" ");
    let mut tree = String::from("path\tdisposition\trequired\trow IDs\tlabel\n");
    for path in &paths {
        writeln!(tree, "{path}\twrite\tyes\t{entry_ids}\tpredicted").unwrap();
    }
    let card = serde_json::to_string_pretty(&json!({
        "project": project, "cards": {(id): {
            "outcome": title, "read_set": [], "write_set": paths, "exports": [],
            "check_cmd": commands.join(" && "), "check_kind": "change"
        }}
    }))
    .map_err(|e| format!("encode card: {e}"))?
        + "\n";
    let evidence = field(item, "evidence_after_deploy")
        .unwrap_or("Open design point: name the live evidence or explain why no deploy is needed.");
    let mut spec = format!(
        "# {id}\n\nOutcome. {title}\n\n- plan_source. {source} SHA-256 {digest}\n- base commit. {base}\n- card SHA-256. {}\n- tree SHA-256. {}\n- evidence_after_deploy. {evidence}\n\n## Entry points\n\n{entries}\n## Acceptance\n\n{acceptance}\n## Tests\n\n{tests}",
        sha256_bytes(card.as_bytes()), sha256_bytes(tree.as_bytes())
    );
    if open_scope || open_checks || field(item, "evidence_after_deploy").is_none() {
        spec.push_str("\n## Open points for design approval\n\n");
    }
    if open_scope {
        spec.push_str("- Name the files and entry points.\n");
    }
    if open_checks {
        spec.push_str("- Name the checks and observable results.\n");
    }
    if field(item, "evidence_after_deploy").is_none() {
        spec.push_str("- Name the live evidence or the reason no deploy is needed.\n");
    }
    Ok([spec, tree, card])
}

/// Stage all new files first and publish without overwriting a prior revision.
fn publish(dir: &Path, id: &str, files: [(&str, String); 3]) -> Result<(), String> {
    let mut staged = Vec::new();
    for (extension, content) in files {
        let path = dir.join(format!("{id}.{extension}"));
        match std::fs::read(&path) {
            Ok(existing) if existing == content.as_bytes() => continue,
            Ok(_) => {
                return Err(format!(
                    "{} already holds a different revision",
                    path.display()
                ))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        }
        let mut temporary =
            tempfile::NamedTempFile::new_in(dir).map_err(|e| format!("stage spec: {e}"))?;
        temporary
            .write_all(content.as_bytes())
            .map_err(|e| format!("stage spec: {e}"))?;
        staged.push((path, temporary));
    }
    for (path, temporary) in staged.into_iter().rev() {
        // The Markdown header is the discovery point and is published last.
        temporary
            .persist_noclobber(&path)
            .map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(())
}
