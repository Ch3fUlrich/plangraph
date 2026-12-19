//! Override the operator's MCP servers in the private OpenCode review config.

use super::LaunchSpec;
use regex::{Captures, Regex};
use serde_json::{json, Map, Value};
use std::{
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
    sync::LazyLock,
};

/// Resolve the caller's config before launch preparation replaces the child's HOME and XDG paths.
pub(super) fn global_config_dirs(lookup: &dyn Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
    let path = |key| {
        lookup(key)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    let user_config = path("XDG_CONFIG_HOME")
        .filter(|path| path.is_absolute())
        .or_else(|| {
            path("HOME")
                .or_else(|| path("USERPROFILE"))
                .map(|home| home.join(".config"))
        });
    let mut dirs: Vec<_> = user_config
        .into_iter()
        .map(|path| path.join("opencode"))
        .collect();
    if let Some(dir) = path("OPENCODE_CONFIG_DIR").filter(|dir| !dirs.contains(dir)) {
        dirs.push(dir);
    }
    dirs
}

/// Resolve the platform-managed config directory using the child environment.
pub(super) fn managed_config_dir(env: &std::collections::BTreeMap<String, String>) -> PathBuf {
    if cfg!(windows) {
        let data = env
            .iter()
            .find(|(key, value)| key.eq_ignore_ascii_case("ProgramData") && !value.is_empty());
        Path::new(data.map_or(r"C:\ProgramData", |(_, value)| value)).join("opencode")
    } else if cfg!(target_os = "macos") {
        PathBuf::from("/Library/Application Support/opencode")
    } else {
        PathBuf::from("/etc/opencode")
    }
}

/// Publish a fresh config in the adapter's private seat directory before OpenCode starts.
pub(super) fn prepare(
    spec: &mut LaunchSpec,
    config_dirs: &[PathBuf],
    managed: &Path,
) -> io::Result<()> {
    let dir = spec
        .env
        .get("OPENCODE_CONFIG_DIR")
        .map(Path::new)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "seat config directory is missing",
            )
        })?;
    if !dir.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "seat config directory must be absolute",
        ));
    }

    let mut definitions = server_inventory(config_dirs.iter().map(PathBuf::as_path))?;
    let managed = server_inventory(std::iter::once(managed))?;
    let managed_enabled = managed
        .values()
        .any(|server| server["enabled"] != false && server["disabled"] != true);
    definitions.extend(managed);
    let servers: Map<String, Value> = definitions
        .into_iter()
        .filter_map(|(name, server)| Some((name, disabled_server(&server)?)))
        .collect();
    let count = servers.len();
    let path = dir.join("opencode.json");
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(file.as_file_mut(), &json!({"mcp": servers}))?;
    file.persist(&path).map_err(|error| error.error)?;
    if managed_enabled {
        // Managed settings are applied after the seat configuration.
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "managed configuration enables an MCP server for this review seat",
        ));
    }
    spec.env.insert(
        "OPENCODE_CONFIG".into(),
        path.to_string_lossy().into_owned(),
    );
    spec.events
        .get_or_insert_with(Vec::new)
        .push(Map::from_iter([
            ("event".into(), json!("opencode_mcp_disabled")),
            ("servers".into(), json!(count)),
        ]));
    Ok(())
}

/// Read the current server inventory, with later OpenCode config files taking precedence.
fn server_inventory<'a>(dirs: impl Iterator<Item = &'a Path>) -> io::Result<Map<String, Value>> {
    let mut definitions = Map::new();
    for path in dirs.flat_map(|dir| {
        ["config.json", "opencode.json", "opencode.jsonc"].map(|name| dir.join(name))
    }) {
        let raw = match fs::read_to_string(path) {
            Ok(raw) => raw,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        let config = parse_jsonc(&raw)?;
        let Some(mcp) = config["mcp"].as_object() else {
            continue;
        };
        let v2 = mcp
            .get("servers")
            .filter(|node| !node["type"].is_string())
            .and_then(Value::as_object);
        let legacy = mcp
            .iter()
            .filter(|(name, _)| v2.is_none() || name.as_str() != "servers");
        for (name, server) in legacy.chain(v2.into_iter().flatten()) {
            definitions.insert(name.clone(), server.clone());
        }
    }
    Ok(definitions)
}

/// Normalize either OpenCode server format to a complete disabled legacy definition.
fn disabled_server(server: &Value) -> Option<Value> {
    let kind = server["type"].as_str()?;
    let transport = match kind {
        "local" => "command",
        "remote" => "url",
        _ => return None,
    };
    // OpenCode needs the transport fields to recognize the per-server override.
    Some(json!({"type": kind, (transport): server.get(transport)?, "enabled": false}))
}

/// Accept OpenCode's JSONC comments and trailing commas without changing quoted strings.
fn parse_jsonc(raw: &str) -> serde_json::Result<Value> {
    static JSONC_TOKENS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"(?sx)
            "(?:\\.|[^"\\])*"
            | , (?:[\x20\t\r\n]+|//[^\r\n]*|/\*.*?\*/)* ([}\]])
            | //[^\r\n]*
            | /\*.*?\*/"#,
        )
        .expect("JSONC token expression is valid")
    });
    let raw = raw.trim_start_matches('\u{feff}');
    serde_json::from_str(raw).or_else(|_| {
        let json = JSONC_TOKENS.replace_all(raw, |token: &Captures<'_>| {
            if token[0].starts_with('"') {
                token[0].to_owned()
            } else {
                token.get(1).map_or(" ", |end| end.as_str()).to_owned()
            }
        });
        serde_json::from_str(&json)
    })
}
