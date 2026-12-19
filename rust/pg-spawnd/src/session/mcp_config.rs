//! Per-session MCP configuration.
use serde_json::Value;
use std::{
    fs, io,
    path::{Path, PathBuf},
};

fn scoped_config(mut config: Value, spawner: &Path, owner_record: &Path) -> Result<Value, String> {
    use pg_worker_core::run::record::HELPER_OWNER_ENV;
    let Some(servers) = config.get_mut("mcpServers") else {
        return Ok(config);
    };
    let servers = servers
        .as_object_mut()
        .ok_or("mcpServers must be an object")?;
    for server in servers.values_mut() {
        if !matches!(server["type"].as_str(), None | Some("stdio")) {
            continue;
        }
        let Some(command) = server["command"].as_str().map(str::to_owned) else {
            continue;
        };
        let mut args = vec![
            Value::from("mcp-owned"),
            Value::from("--"),
            Value::from(command),
        ];
        if let Some(previous) = server.get("args").filter(|value| !value.is_null()) {
            let previous = previous
                .as_array()
                .ok_or("stdio MCP args must be an array")?;
            if previous.iter().any(|arg| !arg.is_string()) {
                return Err("stdio MCP args must be strings".into());
            }
            args.extend(previous.iter().cloned());
        }
        if server["env"].is_null() {
            server["env"] = serde_json::json!({});
        }
        let env = server["env"]
            .as_object_mut()
            .ok_or("stdio MCP env must be an object")?;
        let path = owner_record
            .to_str()
            .ok_or("MCP owner record path is not UTF-8")?;
        env.insert(HELPER_OWNER_ENV.into(), Value::from(path));
        let executable = spawner
            .to_str()
            .ok_or("MCP supervisor executable is not UTF-8")?;
        server["command"] = Value::from(executable);
        server["args"] = Value::Array(args);
    }
    Ok(config)
}

/// Derive a private config for this launch without changing the admitted source profile.
pub(super) fn prepare(source: &Path, record: &Path) -> io::Result<Option<PathBuf>> {
    let data = fs::read(source)?;
    let original: Value = serde_json::from_slice(&data)?;
    let record = record.canonicalize()?;
    let scoped = scoped_config(original.clone(), &std::env::current_exe()?, &record)
        .map_err(io::Error::other)?;
    if scoped == original {
        return Ok(None);
    }
    let path = record.with_file_name("mcp-owned.json");
    pg_worker_core::run::record_io::atomic_write_private(&path, &serde_json::to_vec(&scoped)?)?;
    Ok(Some(path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn fleet_wraps_only_the_current_sessions_stdio_helpers() {
        let http = json!({"type":"http","url":"http://example.invalid/mcp"});
        let input = json!({"mcpServers":{
            "local":{"command":"uvx","args":["fixture"],"env":{"KEEP":"1"}},
            "remote":http
        }});
        let scoped = scoped_config(
            input.clone(),
            Path::new("/fixture/pg-spawnd"),
            Path::new("/fixture/run/record.json"),
        )
        .unwrap();
        let helper = &scoped["mcpServers"]["local"];
        assert_eq!(helper["command"], "/fixture/pg-spawnd");
        assert_eq!(helper["args"], json!(["mcp-owned", "--", "uvx", "fixture"]));
        assert_eq!(helper["env"]["KEEP"], "1");
        assert_eq!(
            helper["env"][pg_worker_core::run::record::HELPER_OWNER_ENV],
            "/fixture/run/record.json"
        );
        assert_eq!(
            scoped["mcpServers"]["remote"],
            input["mcpServers"]["remote"]
        );
        assert!(
            input["mcpServers"]["local"]["env"][pg_worker_core::run::record::HELPER_OWNER_ENV]
                .is_null()
        );
    }
}
