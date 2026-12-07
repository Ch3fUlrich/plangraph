//! `plangraph capabilities check`: the capability map (`capabilities.toml` at the repository root)
//! names one live owner per capability, its purpose, its doc page and every entry point. The check
//! refuses a capability with two rows (two live owners), an entry point present in the tree but
//! not registered, a registered entry point that is gone or registered twice, a retired path that
//! still exists, an owner, twin or doc path that does not exist, a path outside the repository, and
//! a status that contradicts the owner's language.
use crate::capabilities_discover::{discover, Discovered};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

pub const MAP: &str = "capabilities.toml";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Map {
    #[serde(default)]
    capability: Vec<Capability>,
    /// MCP server name to the source of its tool names.
    #[serde(default)]
    mcp_tools: BTreeMap<String, ToolList>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Capability {
    name: String,
    /// One line: what the capability does.
    summary: String,
    /// The page an agent reads instead of the code.
    doc: String,
    /// The one implementation production calls: a file or a directory.
    owner: String,
    language: Language,
    status: Status,
    /// Ids of the entry points that reach this capability (see `capabilities_discover`).
    #[serde(default)]
    entry_points: Vec<String>,
    /// Other implementations that exist but that production does not call (shadows, partial ports).
    #[serde(default)]
    twins: Vec<String>,
    /// Deleted originals; each must stay absent.
    #[serde(default)]
    retired: Vec<String>,
}

#[derive(Deserialize, Clone, Copy, PartialEq, Debug)]
#[serde(rename_all = "lowercase")]
enum Language {
    Rust,
    Python,
    /// POSIX shell and PowerShell scripts.
    Shell,
    /// Units, server configuration and other files that run code they do not contain.
    Config,
}

#[derive(Deserialize, Clone, Copy, PartialEq)]
#[serde(rename_all = "kebab-case")]
enum Status {
    /// The owner is the implementation production calls.
    Live,
    /// A Rust owner is live and the Python original is deleted.
    PortedPythonDead,
    /// A Python owner production calls; no Rust implementation is live.
    PythonOnly,
}

/// Where the tool names of one MCP server come from.
#[derive(Deserialize)]
#[serde(untagged)]
enum ToolList {
    /// `"external"` (the server lives outside the tree) or a JSON file: an array of tool objects.
    File(String),
    /// Names that must each appear quoted in a file that declares the server.
    Names(Vec<String>),
    /// A JSON tool file without the listed names (tools of another server in a shared file).
    Filtered(Filtered),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Filtered {
    from: String,
    except: Vec<String>,
}

/// Every problem of the map `text` against the tree at `root`; `Err` when the map does not parse.
pub fn check_text(root: &Path, text: &str) -> Result<Vec<String>, String> {
    check_map(root, text).map(|(_, problems)| problems)
}

/// The number of capabilities and every problem of the map.
fn check_map(root: &Path, text: &str) -> Result<(usize, Vec<String>), String> {
    let map: Map = toml::from_str(text).map_err(|error| format!("{MAP}: {error}"))?;
    let found = discover(root)?;
    let mut problems = Vec::new();
    let mut owners: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for cap in &map.capability {
        owners.entry(&cap.name).or_default().push(&cap.owner);
    }
    for (name, paths) in &owners {
        if paths.len() > 1 {
            problems.push(format!("{name}: two live owners: {}", paths.join(", ")));
        }
    }
    for cap in &map.capability {
        row_problems(root, cap, &mut problems);
    }
    let present = present_ids(root, &map, &found, &mut problems);
    let mut registered: BTreeMap<&str, &str> = BTreeMap::new();
    for cap in &map.capability {
        for id in &cap.entry_points {
            if let Some(first) = registered.insert(id, &cap.name) {
                problems.push(format!("{id}: registered by {first} and {}", cap.name));
            }
            if !present.contains(id) && !other_command_exists(id, &found) {
                problems.push(format!("{}: entry point {id} does not exist", cap.name));
            }
        }
    }
    for id in &present {
        if !registered.contains_key(id.as_str()) {
            problems.push(format!("{id}: entry point is not registered in {MAP}"));
        }
    }
    Ok((map.capability.len(), problems))
}

fn row_problems(root: &Path, cap: &Capability, problems: &mut Vec<String>) {
    let name = &cap.name;
    if cap.summary.trim().is_empty() || cap.summary.contains('\n') {
        problems.push(format!("{name}: summary must be one non-empty line"));
    }
    let paths = [("owner", &cap.owner), ("doc", &cap.doc)]
        .into_iter()
        .chain(cap.twins.iter().map(|twin| ("twin", twin)));
    for (role, path) in paths {
        match repo_path(root, path) {
            None => problems.push(format!("{name}: {role} {path} is not a repository path")),
            Some(full) if !full.exists() => {
                problems.push(format!("{name}: {role} {path} does not exist"))
            }
            Some(_) => {}
        }
    }
    for path in &cap.retired {
        match repo_path(root, path) {
            None => problems.push(format!("{name}: retired {path} is not a repository path")),
            Some(full) if full.exists() => problems.push(format!(
                "{name}: retired {path} still exists, a second live owner"
            )),
            Some(_) => {}
        }
    }
    if let Some(problem) = status_problem(cap) {
        problems.push(format!("{name}: {problem}"));
    }
}

/// The discovered ids plus `mcp-tool:SERVER/TOOL` for each tool of each discovered server.
fn present_ids(
    root: &Path,
    map: &Map,
    found: &Discovered,
    problems: &mut Vec<String>,
) -> BTreeSet<String> {
    let mut present = found.ids.clone();
    for (server, files) in &found.mcp_servers {
        let tools = match map.mcp_tools.get(server) {
            None => {
                problems.push(format!(
                    "mcp:{server}: no [mcp_tools] entry names its tools"
                ));
                continue;
            }
            Some(list) => tool_names(root, server, list, files, problems),
        };
        for tool in tools {
            present.insert(format!("mcp-tool:{server}/{tool}"));
        }
    }
    present
}

fn tool_names(
    root: &Path,
    server: &str,
    list: &ToolList,
    files: &[PathBuf],
    problems: &mut Vec<String>,
) -> Vec<String> {
    let (path, except): (&str, &[String]) = match list {
        ToolList::File(path) if path == "external" => return Vec::new(),
        ToolList::File(path) => (path, &[]),
        ToolList::Filtered(Filtered { from, except }) => (from, except),
        ToolList::Names(names) => {
            let texts: Vec<String> = files
                .iter()
                .filter_map(|file| fs::read_to_string(file).ok())
                .collect();
            for name in names {
                let quoted = format!("\"{name}\"");
                if !texts.iter().any(|text| text.contains(&quoted)) {
                    problems.push(format!("mcp:{server}: tool {name} is not in its source"));
                }
            }
            return names.clone();
        }
    };
    let parsed = repo_path(root, path)
        .and_then(|full| fs::read_to_string(full).ok())
        .and_then(|text| serde_json::from_str::<Vec<serde_json::Value>>(&text).ok());
    let Some(tools) = parsed else {
        problems.push(format!("mcp:{server}: {path} is not a JSON array of tools"));
        return Vec::new();
    };
    tools
        .iter()
        .filter_map(|tool| tool.get("name").and_then(|n| n.as_str()))
        .filter(|name| !except.iter().any(|skip| skip == name))
        .map(str::to_string)
        .collect()
}

/// A `cmd:BIN WORD` for a binary without a command table exists when its crate's source quotes
/// `"WORD"`; only the `plangraph` commands are discovered.
fn other_command_exists(id: &str, found: &Discovered) -> bool {
    let Some((bin, word)) = id
        .strip_prefix("cmd:")
        .and_then(|rest| rest.split_once(' '))
    else {
        return false;
    };
    if bin == "plangraph" {
        return false;
    }
    let Some(crate_dir) = found.bins.get(bin) else {
        return false;
    };
    let quoted = format!("\"{word}\"");
    let mut stack = vec![crate_dir.join("src")];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "rs")
                && fs::read_to_string(&path).is_ok_and(|text| text.contains(&quoted))
            {
                return true;
            }
        }
    }
    false
}

fn status_problem(cap: &Capability) -> Option<String> {
    let by_extension = match Path::new(&cap.owner).extension().and_then(|e| e.to_str()) {
        Some("rs") => Some(Language::Rust),
        Some("py") => Some(Language::Python),
        Some("sh" | "ps1") => Some(Language::Shell),
        _ => None,
    };
    if by_extension.is_some_and(|language| language != cap.language) {
        return Some(format!(
            "owner {} is not {:?} code",
            cap.owner, cap.language
        ));
    }
    match cap.status {
        Status::PythonOnly if cap.language != Language::Python => {
            Some("python-only needs a python owner".into())
        }
        Status::PortedPythonDead if cap.language != Language::Rust => {
            Some("ported-python-dead needs a rust owner".into())
        }
        Status::PortedPythonDead if cap.retired.is_empty() => {
            Some("ported-python-dead names no retired original".into())
        }
        _ => None,
    }
}

/// `root` joined with a relative path that stays inside it, else `None`.
fn repo_path(root: &Path, path: &str) -> Option<PathBuf> {
    let relative = Path::new(path);
    let inside = !path.is_empty()
        && relative
            .components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir));
    inside.then(|| root.join(relative))
}

/// `capabilities check [--root DIR]`: 0 clean, 1 problems (one per line on stderr), 2 unreadable map.
pub fn run(args: &[String]) -> i32 {
    let root = match args {
        [check] if check == "check" => Path::new("."),
        [check, flag, root] if check == "check" && flag == "--root" => Path::new(root),
        _ => {
            eprintln!("usage: plangraph capabilities check [--root DIR]");
            return 2;
        }
    };
    let text = match fs::read_to_string(root.join(MAP)) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("{}: {error}", root.join(MAP).display());
            return 2;
        }
    };
    match check_map(root, &text) {
        Err(error) => {
            eprintln!("{error}");
            2
        }
        Ok((count, problems)) if problems.is_empty() => {
            println!(
                "{MAP}: {count} capabilities, one live owner each, every entry point registered"
            );
            0
        }
        Ok((_, problems)) => {
            for problem in &problems {
                eprintln!("{problem}");
            }
            1
        }
    }
}
