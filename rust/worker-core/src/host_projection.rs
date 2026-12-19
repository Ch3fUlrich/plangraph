//! Generate the spawner's remote routes and public repository paths from a host registry.

use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::{env, fs};

const PS: &str = "ps-hosts.json";
const OVERFLOW: &str = "overflow-hosts.json";

/// Report rejected fields without dumping the registry or unbounded values.
#[derive(Debug, thiserror::Error)]
pub enum ProjectionError {
    #[error("invalid registry field {field}: {value}")]
    Field { field: String, value: String },
    #[error("host registry could not be read")]
    Read(#[source] io::Error),
    #[error("invalid host registry JSON at line {line}, column {column}")]
    Json { line: usize, column: usize },
    #[error("could not write {file}")]
    Write {
        file: &'static str,
        #[source]
        error: io::Error,
    },
}

/// Name the invalid input even if it is absent or has the wrong type.
fn rejected(field: impl Into<String>, value: &Value) -> ProjectionError {
    let value = match value {
        Value::Array(_) => "<array>".into(),
        Value::Object(_) => "<object>".into(),
        Value::String(value) => {
            let redacted = crate::redact::redact_source(value);
            let short: String = redacted.chars().take(100).collect();
            format!("{short:?}")
        }
        value => value.to_string(),
    };
    ProjectionError::Field {
        field: field.into(),
        value,
    }
}

/// Locate the config directory shared by projections and the spawner.
pub fn config_dir(home: &Path) -> PathBuf {
    env::var_os("XDG_CONFIG_HOME")
        .filter(|root| !root.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"))
        .join("plangraph")
}

/// Read a registry document without embedding its contents in parse errors.
pub fn read_registry(mut input: impl Read) -> Result<Value, ProjectionError> {
    let mut buffer = Vec::new();
    input
        .read_to_end(&mut buffer)
        .map_err(ProjectionError::Read)?;
    serde_json::from_slice(&buffer).map_err(|error| ProjectionError::Json {
        line: error.line(),
        column: error.column(),
    })
}

/// Load a registry from disk using the same diagnostics as the stdin reader.
pub fn read_file(path: &Path) -> Result<Value, ProjectionError> {
    let input = fs::File::open(path).map_err(ProjectionError::Read)?;
    read_registry(input)
}

/// Select paths only from repositories the registry declares public.
fn public_paths(
    repos: &Value,
    public: &BTreeSet<&str>,
    windows: bool,
    host: &str,
) -> Result<Map<String, Value>, ProjectionError> {
    repos
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(id, _)| public.contains(id.as_str()))
        .map(|(id, repo)| {
            let raw = &repo["root"];
            raw.as_str()
                .filter(|root| checkout_root(root, windows))
                .ok_or_else(|| rejected(format!("{host}.repos.{id}.root"), raw))?;
            Ok((id.clone(), raw.clone()))
        })
        .collect()
}

/// Extract a string that must be present in a specific host field.
fn string_field<'a>(value: &'a Value, path: &str) -> Result<&'a str, ProjectionError> {
    value.as_str().ok_or_else(|| rejected(path, value))
}

/// Limit generated checkout roots to syntax used by the remote command consumers.
fn checkout_root(root: &str, windows: bool) -> bool {
    let rest = if windows {
        let [drive, b':', b'/' | b'\\', ..] = root.as_bytes() else {
            return false;
        };
        if !drive.is_ascii_alphabetic() {
            return false;
        }
        &root[3..]
    } else {
        let Some(rest) = root.strip_prefix('/') else {
            return false;
        };
        rest
    };
    rest.bytes().all(|byte| {
        byte.is_ascii_alphanumeric() || b"_ ./-".contains(&byte) || (windows && byte == b'\\')
    })
}

/// Use a nonempty SSH override or the host id and preserve the accepted destination syntax.
fn target<'a>(host: &'a Value, id: &'a str, path: &str) -> Result<&'a str, ProjectionError> {
    let raw = &host["ssh_target"];
    let override_ = match raw {
        Value::Null => "",
        _ => string_field(raw, &format!("{path}.ssh_target"))?,
    };
    let target = if override_.is_empty() { id } else { override_ };
    if target.starts_with(|c: char| c.is_ascii_alphanumeric())
        && target
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_@.:-".contains(&byte))
    {
        return Ok(target);
    }
    Err(rejected(format!("{path}.ssh_target"), raw))
}

/// Retain WSL-specific transport settings when a Linux guest uses a Windows hop.
fn hop(host: &Value, windows: bool, path: &str) -> Result<Map<String, Value>, ProjectionError> {
    let mut hop = Map::new();
    let raw = &host["wsl_distro"];
    if !raw.is_null() {
        let distro = string_field(raw, &format!("{path}.wsl_distro"))?;
        if windows
            || !distro.starts_with(|c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '.'))
            || !distro
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
        {
            return Err(rejected(format!("{path}.wsl_distro"), raw));
        }
        hop.insert("wsl_distro".into(), raw.clone());
        if let Some(raw) = host["env"].get("PATH") {
            let key = format!("{path}.env.PATH");
            let value = string_field(raw, &key)?;
            if !crate::host_command::valid_wsl_path(value) {
                return Err(rejected(key, raw));
            }
            hop.insert("env".into(), json!({"PATH": value}));
        }
    }
    Ok(hop)
}

/// Project the shared transport and spawner path into the remote ps and overflow formats.
fn ssh_routes(
    host: &Value,
    index: usize,
    name: &str,
    public: &BTreeSet<&str>,
) -> Result<(Value, Option<Value>), ProjectionError> {
    let path = format!("hosts[{index}]");
    if host["transport"] != "ssh" {
        return Err(rejected(format!("{path}.transport"), &host["transport"]));
    }
    if !crate::hosts::valid_id(name) {
        return Err(rejected(format!("{path}.id"), &host["id"]));
    }
    let windows = string_field(&host["os"], &format!("{path}.os"))? == "windows";
    let repos = &host["repos"];
    let raw = &repos["plangraph"]["root"];
    let root = raw
        .as_str()
        .filter(|root| checkout_root(root, windows))
        .ok_or_else(|| rejected(format!("{path}.repos.plangraph.root"), raw))?;
    let target = target(host, name, &path)?;
    let hop = hop(host, windows, &path)?;
    let src = format!("{}/src", root.trim_end_matches(['/', '\\']));
    let mut ps = hop.clone();
    ps.insert("name".into(), json!(name));
    ps.insert("target".into(), json!(target));
    ps.insert(if windows { "win_src" } else { "src" }.into(), json!(src));
    let state = host
        .get("state_dir")
        .filter(|value| !value.is_null() && *value != "");
    if let Some(state) = state {
        // Preserve malformed state metadata so readers reject the route, rather than using a default.
        ps.insert("state_dir".into(), state.clone());
    }
    if windows {
        return Ok((Value::Object(ps), None));
    }

    let raw_floor = &host["caps"]["mem_floor_mb"];
    let floor = raw_floor
        .as_u64()
        .ok_or_else(|| rejected(format!("{path}.caps.mem_floor_mb"), raw_floor))?;
    let mut overflow = hop;
    overflow.extend([
        ("ssh".into(), json!(target)),
        ("repo".into(), json!(root)),
        ("spawner_src".into(), json!(src)),
        ("floor_mb".into(), json!(floor)),
    ]);
    if let Some(roles) = host.get("roles") {
        let state = host
            .get("state_dir")
            .ok_or_else(|| rejected(format!("{path}.state_dir"), &Value::Null))?;
        overflow.extend([
            ("roles".into(), roles.clone()),
            ("state_dir".into(), state.clone()),
            (
                "placement_fallback".into(),
                host.get("placement_fallback")
                    .cloned()
                    .unwrap_or(json!(false)),
            ),
            (
                "repos".into(),
                Value::Object(public_paths(repos, public, windows, &path)?),
            ),
            (
                "session_unit".into(),
                host["env"]["PG_SESSION_UNIT"].clone(),
            ),
            ("registry".into(), json!(true)),
            (
                "remote_placement".into(),
                json!(host["remote_placement"] == true),
            ),
        ]);
    }
    if let Some(mounts) = host["env"]["PLANGRAPH_WORK_MOUNTS"]
        .as_str()
        .filter(|s| !s.is_empty())
    {
        overflow.insert(
            "work_mounts".into(),
            json!(mounts.split(':').collect::<Vec<_>>()),
        );
    }
    Ok((Value::Object(ps), Some(Value::Object(overflow))))
}

/// Read public repository IDs, using the default only when the key is absent.
pub fn public_repo_ids(registry: &Value) -> Result<BTreeSet<&str>, ProjectionError> {
    match registry.get("public_repos") {
        None => Ok(BTreeSet::from(["plangraph"])),
        Some(value) => value
            .as_array()
            .ok_or_else(|| rejected("public_repos", value))?
            .iter()
            .enumerate()
            .map(|(index, id)| string_field(id, &format!("public_repos[{index}]")))
            .collect(),
    }
}

/// Derive both projection documents before any file can be written.
pub fn generate(registry: &Value) -> Result<Value, ProjectionError> {
    let hosts = registry["hosts"]
        .as_array()
        .ok_or_else(|| rejected("hosts", &registry["hosts"]))?;
    let public = public_repo_ids(registry)?;
    let local = registry["self"].as_str().filter(|name| !name.is_empty());
    let mut ps = Vec::new();
    let mut overflow = Map::new();
    let mut paths = Map::new();
    let mut seen = BTreeSet::new();
    for (index, host) in hosts.iter().enumerate() {
        let field = format!("hosts[{index}].id");
        let name = string_field(&host["id"], &field)?;
        if !seen.insert(name.to_ascii_lowercase()) {
            return Err(rejected(field, &host["id"]));
        }
        if local.is_some_and(|local| {
            name.to_lowercase() == local.to_lowercase()
                || host["aliases"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .any(|alias| alias.to_lowercase() == local.to_lowercase())
        }) {
            paths.extend(public_paths(
                &host["repos"],
                &public,
                host["os"] == "windows",
                &format!("hosts[{index}]"),
            )?);
        }
        if host["transport"] == "local" || host["repos"]["plangraph"].is_null() {
            continue;
        }
        let (row, placement) = ssh_routes(host, index, name, &public)?;
        ps.push(row);
        if let Some(placement) = placement {
            overflow.insert(name.into(), placement);
        }
    }
    let roots = paths.values().collect::<Vec<_>>();
    let mut placements = json!({"hosts": overflow, "public_repos": roots});
    if !paths.is_empty() {
        placements["public_repo_ids"] = Value::Object(paths);
    }
    Ok(json!({PS: {"hosts": ps}, OVERFLOW: placements}))
}

/// Index remote checkout routes by unique name or alias, and group routes sharing a target.
pub fn remote_sources(registry: &Value) -> Result<Value, ProjectionError> {
    let generated = generate(registry)?;
    let hosts = generated[PS]["hosts"].as_array().unwrap();
    let routes: BTreeMap<_, _> = hosts
        .iter()
        .filter_map(|route| Some((route["name"].as_str()?, route)))
        .collect();
    let mut names = BTreeMap::new();
    let mut targets = BTreeMap::<_, Vec<&Value>>::new();
    for (index, host) in registry["hosts"].as_array().unwrap().iter().enumerate() {
        let id = host["id"].as_str().unwrap();
        let Some(&route) = routes.get(id) else {
            continue;
        };
        let aliases = match host.get("aliases") {
            None => &[][..],
            Some(aliases) => aliases
                .as_array()
                .map(Vec::as_slice)
                .ok_or_else(|| rejected(format!("hosts[{index}].aliases"), aliases))?,
        };
        let field = format!("hosts[{index}].aliases");
        for name in std::iter::once(Ok(id)).chain(aliases.iter().map(|v| string_field(v, &field))) {
            names
                .entry(name?.to_lowercase())
                .and_modify(|entry: &mut Option<&Value>| {
                    if entry.is_some_and(|found| !std::ptr::eq(found, route)) {
                        *entry = None;
                    }
                })
                .or_insert(Some(route));
        }
        targets
            .entry(route["target"].as_str().unwrap().to_lowercase())
            .or_default()
            .push(route);
    }
    Ok(json!({"names": names, "targets": targets}))
}

/// List projection differences and optionally publish each changed file atomically.
pub fn sync(
    registry: &Value,
    directory: &Path,
    write: bool,
) -> Result<Vec<&'static str>, ProjectionError> {
    let generated = generate(registry)?;
    let mut changed = Vec::new();
    for name in [PS, OVERFLOW] {
        let path = directory.join(name);
        let current = fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
        if current.as_ref() == Some(&generated[name]) {
            continue;
        }
        changed.push(name);
        if write {
            let text = format!("{:#}\n", generated[name]);
            crate::run::record_io::atomic_write_private(&path, text.as_bytes())
                .map_err(|error| ProjectionError::Write { file: name, error })?;
        }
    }
    Ok(changed)
}

/// Print projection changes in the same format as the fleet-sync command.
pub fn report(changed: &[&str], mut out: impl Write) -> io::Result<()> {
    write!(out, "{} files differ", changed.len())?;
    if !changed.is_empty() {
        write!(out, ": {}", changed.join(", "))?;
    }
    writeln!(out)
}

#[cfg(test)]
#[path = "host_projection_tests.rs"]
mod tests;
