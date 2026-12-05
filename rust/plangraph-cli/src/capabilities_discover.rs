//! The entry points present in a repository tree, as the ids `capabilities.toml` registers:
//! `bin:NAME` (each Cargo binary target under `rust/`), `cmd:plangraph WORD` (each top-level
//! command of the `plangraph` binary), `console:NAME` (each `[project.scripts]` entry of
//! `pyproject.toml`), `tool:PATH` (each script under `tools/`), `script:PATH` (each script under
//! `deploy/`), `unit:PATH` (each systemd unit, timer, socket or path file under `deploy/`) and
//! `mcp:NAME` (each MCP server: a `.mcp.json` entry or a server that names itself in source).
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

/// Directory names never walked: build output, VCS and tool state, vendored code.
const SKIP_DIRS: [&str; 4] = ["target", "node_modules", "__pycache__", "vendor"];
const SCRIPT_EXTENSIONS: [&str; 8] = ["py", "sh", "ps1", "cmd", "mjs", "cjs", "js", "ts"];
const UNIT_KINDS: [&str; 4] = [".service", ".timer", ".socket", ".path"];

#[derive(Default)]
pub struct Discovered {
    pub ids: BTreeSet<String>,
    /// Binary name to the directory of its crate.
    pub bins: BTreeMap<String, PathBuf>,
    /// MCP server name to the files that declare it.
    pub mcp_servers: BTreeMap<String, Vec<PathBuf>>,
}

pub fn discover(root: &Path) -> Result<Discovered, String> {
    let mut found = Discovered::default();
    let files = walk(root);
    for file in &files {
        let rel = file
            .strip_prefix(root)
            .expect("walked below root")
            .to_string_lossy()
            .replace('\\', "/");
        let name = file.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if rel.starts_with("rust/") && name == "Cargo.toml" {
            for bin in cargo_bins(file)? {
                found.bins.insert(bin, file.parent().unwrap().to_path_buf());
            }
        } else if rel.starts_with("tools/") && is_script(file) {
            found.ids.insert(format!("tool:{rel}"));
        } else if rel.starts_with("deploy/") && is_unit(name) {
            found.ids.insert(format!("unit:{rel}"));
        } else if rel.starts_with("deploy/") && is_script(file) {
            found.ids.insert(format!("script:{rel}"));
        }
        if name == ".mcp.json" {
            for server in mcp_json_servers(file)? {
                found
                    .mcp_servers
                    .entry(server)
                    .or_default()
                    .push(file.clone());
            }
        }
        if is_source(&rel) {
            for server in source_servers(file) {
                found
                    .mcp_servers
                    .entry(server)
                    .or_default()
                    .push(file.clone());
            }
        }
    }
    for bin in found.bins.keys() {
        found.ids.insert(format!("bin:{bin}"));
    }
    if found.bins.contains_key("plangraph") {
        for command in crate::commands::COMMANDS {
            found.ids.insert(format!("cmd:plangraph {command}"));
        }
    }
    for script in console_scripts(&root.join("pyproject.toml"))? {
        found.ids.insert(format!("console:{script}"));
    }
    for server in found.mcp_servers.keys() {
        found.ids.insert(format!("mcp:{server}"));
    }
    Ok(found)
}

fn walk(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                if !name.starts_with('.') && !SKIP_DIRS.contains(&name.as_str()) {
                    stack.push(path);
                }
            } else if kind.is_file() {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

/// A script file: a Python, shell, PowerShell, batch, JavaScript or TypeScript extension, or a
/// `#!` first line under any name.
fn is_script(path: &Path) -> bool {
    let known = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|extension| SCRIPT_EXTENSIONS.contains(&extension));
    known || fs::read(path).is_ok_and(|bytes| bytes.starts_with(b"#!"))
}

/// `x.service`, `x.timer`, ... also as a `.in` or `.example` template.
fn is_unit(name: &str) -> bool {
    let base = name
        .strip_suffix(".in")
        .or_else(|| name.strip_suffix(".example"))
        .unwrap_or(name);
    UNIT_KINDS.iter().any(|kind| base.ends_with(kind))
}

/// Production source that may declare an MCP server: Python under `src/` and `tools/`, Rust under
/// `rust/*/src/` outside test files.
fn is_source(rel: &str) -> bool {
    let test = rel.contains("/tests/") || rel.ends_with("tests.rs") || rel.contains("/test_");
    let python = (rel.starts_with("src/") || rel.starts_with("tools/")) && rel.ends_with(".py");
    let rust = rel.starts_with("rust/") && rel.contains("/src/") && rel.ends_with(".rs");
    !test && (python || rust)
}

/// The binary targets of one Cargo manifest, as Cargo infers and declares them.
fn cargo_bins(manifest: &Path) -> Result<Vec<String>, String> {
    let text = fs::read_to_string(manifest).map_err(|e| format!("{}: {e}", manifest.display()))?;
    let value: toml::Value =
        toml::from_str(&text).map_err(|e| format!("{}: {e}", manifest.display()))?;
    let Some(package) = value.get("package") else {
        return Ok(Vec::new());
    };
    let crate_dir = manifest.parent().unwrap();
    let package_name = package.get("name").and_then(|n| n.as_str()).unwrap_or("");
    let mut explicit: Vec<(String, Option<PathBuf>)> = Vec::new();
    for bin in value
        .get("bin")
        .and_then(|b| b.as_array())
        .into_iter()
        .flatten()
    {
        if let Some(name) = bin.get("name").and_then(|n| n.as_str()) {
            let path = bin
                .get("path")
                .and_then(|p| p.as_str())
                .map(|p| crate_dir.join(p));
            explicit.push((name.to_string(), path));
        }
    }
    let mut bins: Vec<String> = explicit.iter().map(|(name, _)| name.clone()).collect();
    let autobins = package.get("autobins").and_then(|a| a.as_bool()) != Some(false);
    if autobins {
        let mut inferred = Vec::new();
        let main = crate_dir.join("src/main.rs");
        if main.is_file() {
            inferred.push((package_name.to_string(), main));
        }
        if let Ok(entries) = fs::read_dir(crate_dir.join("src/bin")) {
            for entry in entries.flatten() {
                let path = entry.path();
                let stem = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_string();
                if path.extension().is_some_and(|e| e == "rs") {
                    inferred.push((stem, path));
                } else if path.join("main.rs").is_file() {
                    inferred.push((stem, path.join("main.rs")));
                }
            }
        }
        for (name, path) in inferred {
            let claimed = explicit
                .iter()
                .any(|(other, other_path)| *other == name || other_path.as_ref() == Some(&path));
            if !claimed {
                bins.push(name);
            }
        }
    }
    Ok(bins)
}

fn console_scripts(pyproject: &Path) -> Result<Vec<String>, String> {
    let Ok(text) = fs::read_to_string(pyproject) else {
        return Ok(Vec::new());
    };
    let value: toml::Value =
        toml::from_str(&text).map_err(|e| format!("{}: {e}", pyproject.display()))?;
    let scripts = value
        .get("project")
        .and_then(|p| p.get("scripts"))
        .and_then(|s| s.as_table());
    Ok(scripts
        .into_iter()
        .flat_map(|t| t.keys().cloned())
        .collect())
}

fn mcp_json_servers(path: &Path) -> Result<Vec<String>, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let value: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    let servers = value.get("mcpServers").and_then(|s| s.as_object());
    Ok(servers
        .into_iter()
        .flat_map(|s| s.keys().cloned())
        .collect())
}

/// Server names a source file gives itself in an MCP `initialize` reply.
fn source_servers(path: &Path) -> Vec<String> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    if !text.contains("serverInfo") && !text.contains("with_server_info") {
        return Vec::new();
    }
    let literal = Regex::new(
        r#""serverInfo"\s*:\s*\{\s*"name"\s*:\s*(?:"([^"]+)"|([A-Z_][A-Z0-9_]*))|with_server_info\(\s*Implementation::new\(\s*"([^"]+)""#,
    )
    .expect("valid server pattern");
    let mut names = Vec::new();
    for capture in literal.captures_iter(&text) {
        if let Some(name) = capture.get(1).or_else(|| capture.get(3)) {
            names.push(name.as_str().to_string());
        } else if let Some(constant) = capture.get(2) {
            let definition = Regex::new(&format!(
                r#"(?m)^\s*(?:pub\s+)?(?:const\s+)?{}\s*(?::[^=]+)?=\s*["']([^"']+)["']"#,
                constant.as_str()
            ))
            .expect("valid constant pattern");
            if let Some(value) = definition.captures(&text).and_then(|c| c.get(1)) {
                names.push(value.as_str().to_string());
            }
        }
    }
    names
}
