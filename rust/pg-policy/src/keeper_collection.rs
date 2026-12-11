//! Refuse new file-content decisions in the keeper's collection hook.
use pg_worker_core::retired::tracked;
use std::path::Path;
use tree_sitter::{Node, Parser};

fn broad(node: Node<'_>, source: &str) -> bool {
    if node.kind() == "call" {
        if let Some(function) = node.child_by_field_name("function") {
            let name = &source[function.byte_range()];
            if name == "open"
                || name.ends_with(".open")
                || name.ends_with(".read_text")
                || name.ends_with(".read_bytes")
            {
                return true;
            }
        }
    }
    let mut cursor = node.walk();
    let found = node
        .named_children(&mut cursor)
        .any(|child| broad(child, source));
    found
}

fn content_hooks(source: &str) -> Result<Vec<&str>, String> {
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_python::LANGUAGE.into())
        .map_err(|error| error.to_string())?;
    let tree = parser
        .parse(source, None)
        .ok_or("cannot parse test collection hooks")?;
    let root = tree.root_node();
    let mut cursor = root.walk();
    Ok(root
        .named_children(&mut cursor)
        .filter_map(|node| {
            let function = if node.kind() == "decorated_definition" {
                node.child_by_field_name("definition")?
            } else {
                node
            };
            let name = function.child_by_field_name("name")?;
            (&source[name.byte_range()] == "pytest_ignore_collect" && broad(function, source))
                .then(|| &source[function.byte_range()])
        })
        .collect())
}

/// Compare whole-file content tests in the committed pytest collection hook.
pub(super) fn regressions(repo: &Path, base: &str, head: &str) -> Result<Vec<String>, String> {
    const PATH: &str = "tests/conftest.py";
    let prior = tracked(repo, base, PATH)?.unwrap_or_default();
    let next = tracked(repo, head, PATH)?.unwrap_or_default();
    let old = content_hooks(&prior)?;
    if content_hooks(&next)?.iter().any(|hook| !old.contains(hook)) {
        return Ok(vec![format!("{PATH}: pytest_ignore_collect reads source to skip a whole file. Name individual tests and give each skip a reason (D-7209).")]);
    }
    Ok(vec![])
}
