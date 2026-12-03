//! Bind fleet inventory identities before sending a bearer token to a keeper.
use super::{Failure, Request};
use pg_worker_core::host_command;
use regex::Regex;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

#[derive(Deserialize)]
struct Host {
    host: String,
    node_id: String,
    key_id: String,
    key_file: String,
}

#[derive(Deserialize)]
struct Inventory {
    hosts: Vec<Host>,
    #[serde(default)]
    agents: Option<BTreeMap<String, String>>,
    #[serde(default = "default_port")]
    port: u16,
}

impl Inventory {
    fn host_for<'a>(&'a self, identity: &'a str) -> &'a str {
        self.agents
            .as_ref()
            .and_then(|agents| agents.get(identity))
            .map_or(identity, String::as_str)
    }
}

fn default_port() -> u16 {
    8765
}

pub(super) struct Environment {
    pub(super) host: String,
    inventory: Inventory,
    status: Value,
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

fn read_object(path: &str, label: &str) -> Result<Value, Failure> {
    let data = std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .ok_or_else(|| {
            let name = Path::new(path)
                .file_name()
                .unwrap_or_default()
                .to_string_lossy();
            Failure::Refused(format!("{label} is unreadable: {name}"))
        })?;
    if !data.is_object() {
        return Err(Failure::Refused(format!("{label} must hold a JSON object")));
    }
    Ok(data)
}

impl Environment {
    pub(super) fn load() -> Result<Self, Failure> {
        let inventory_path = env("FLEET_MSG_INVENTORY").ok_or_else(|| {
            Failure::Refused("FLEET_MSG_INVENTORY is not set (host inventory JSON)".into())
        })?;
        let host = env("FLEET_MSG_HOST").ok_or_else(|| {
            Failure::Refused("FLEET_MSG_HOST is not set (this host's fleet-bus name)".into())
        })?;
        if env("FLEET_MSG_KEY").is_some() {
            return Err(Failure::Refused(
                "key material belongs in the key file, not the environment".into(),
            ));
        }
        let inventory = inventory(read_object(&inventory_path, "inventory")?, &host)?;
        let status = if let Some(path) = env("FLEET_MSG_STATUS_FILE") {
            read_object(&path, "status snapshot")?
        } else {
            let mut command = Command::new("tailscale");
            command.args(["status", "--json"]);
            host_command::output(&mut command, Duration::from_secs(5))
                .ok()
                .and_then(|output| serde_json::from_slice(&output).ok())
                .unwrap_or(Value::Null)
        };
        Ok(Self {
            host,
            inventory,
            status,
        })
    }

    pub(super) fn connect(&self, identity: &str) -> Result<Keeper, Failure> {
        let unavailable =
            || Failure::Refused(format!("unknown agent or unavailable host: '{identity}'"));
        let endpoints = endpoints(&self.inventory, &self.status);
        let host = self.inventory.host_for(identity);
        let url = endpoints.get(host).ok_or_else(unavailable)?;
        let expected = self
            .inventory
            .hosts
            .iter()
            .filter(|entry| endpoints.get(&entry.host) == Some(url));
        let mut health = agent(2)
            .get(format!("{url}/v1/health"))
            .header("Accept", "application/json")
            .call()
            .map_err(|_| unavailable())?;
        if !health.status().is_success() {
            return Err(unavailable());
        }
        let health = health
            .body_mut()
            .read_json::<Value>()
            .map_err(|_| unavailable())?;
        if !identity_ok(&health, expected) {
            return Err(unavailable());
        }
        let token = env("PG_TOKEN_FILE")
            .map(|file| {
                std::fs::read_to_string(file)
                    .map_err(|_| Failure::Refused("token file is unreadable".into()))
            })
            .transpose()?;
        Ok(Keeper {
            url: url.clone(),
            authorization: token.map(|token| format!("Bearer {}", token.trim())),
            agent: agent(10),
        })
    }
}

fn inventory(data: Value, local: &str) -> Result<Inventory, Failure> {
    if data["hosts"].as_array().is_none_or(Vec::is_empty) {
        return Err(Failure::Refused(
            "inventory needs a nonempty hosts list".into(),
        ));
    }
    let invalid = || Failure::Refused("inventory host entries are not usable".into());
    let inventory: Inventory = serde_json::from_value(data).map_err(|_| invalid())?;
    let local = inventory
        .hosts
        .iter()
        .find(|entry| entry.host == local)
        .ok_or_else(|| {
            Failure::Refused(format!(
                "host '{local}' is not provisioned in the inventory"
            ))
        })?;
    if local.key_id.is_empty() || local.key_file.is_empty() {
        return Err(Failure::Refused(format!(
            "host '{}' has no key_file/key_id in the inventory",
            local.host
        )));
    }
    let (mut names, mut nodes, mut keys) = (HashSet::new(), HashSet::new(), HashSet::new());
    for host in &inventory.hosts {
        if !names.insert(host.host.as_str())
            || !nodes.insert(&host.node_id)
            || !keys.insert(&host.key_id)
        {
            return Err(invalid());
        }
    }
    if inventory
        .agents
        .iter()
        .flatten()
        .any(|(alias, host)| names.contains(alias.as_str()) || !names.contains(host.as_str()))
    {
        return Err(invalid());
    }
    Ok(inventory)
}

fn endpoints(inventory: &Inventory, status: &Value) -> BTreeMap<String, String> {
    let local = status.get("Self");
    let local_key = local
        .and_then(|node| node["PublicKey"].as_str())
        .filter(|key| !key.trim().is_empty());
    if local.is_some() && local_key.is_none() {
        return BTreeMap::new();
    }
    let dns = Regex::new(r"^[A-Za-z0-9](?:[A-Za-z0-9.-]{0,251}[A-Za-z0-9])?$")
        .expect("valid keeper DNS expression");
    inventory
        .hosts
        .iter()
        .filter_map(|host| {
            let is_local = Some(host.node_id.as_str()) == local_key;
            let peer = if is_local {
                local?
            } else {
                status["Peer"].get(&host.node_id)?
            };
            if peer["Online"] != true {
                return None;
            }
            let name = match peer.get("DNSName") {
                None | Some(Value::Null) => peer["HostName"].as_str()?,
                // Match the Python clients' fallback for falsy JSON values.
                Some(value)
                    if value == ""
                        || value == false
                        || value.as_f64() == Some(0.0)
                        || value.as_array().is_some_and(Vec::is_empty)
                        || value.as_object().is_some_and(serde_json::Map::is_empty) =>
                {
                    peer["HostName"].as_str()?
                }
                Some(value) => value.as_str()?,
            }
            .trim_end_matches('.');
            if !dns.is_match(name) {
                return None;
            }
            let address = if is_local { "127.0.0.1" } else { name };
            Some((
                host.host.clone(),
                format!("http://{address}:{}", inventory.port),
            ))
        })
        .collect()
}

fn identity_ok<'a>(health: &Value, expected: impl Iterator<Item = &'a Host>) -> bool {
    if health["status"] != "ok" && health.get("key_id").is_none() {
        return false;
    }
    match &health["key_id"] {
        Value::Null => true, // Older keepers do not return an identity claim.
        Value::String(key) => expected.into_iter().all(|host| host.key_id == *key),
        Value::Object(claim) => expected.into_iter().all(|host| {
            claim.get(&host.host).and_then(Value::as_str) == Some(host.key_id.as_str())
        }),
        _ => false,
    }
}

fn agent(seconds: u64) -> ureq::Agent {
    ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(seconds)))
        .http_status_as_error(false)
        .build()
        .into()
}

pub(super) struct Keeper {
    url: String,
    authorization: Option<String>,
    agent: ureq::Agent,
}

impl Keeper {
    pub(super) fn request(&self, request: Request) -> Result<Value, Failure> {
        let transport = |_| Failure::Transport("unreachable (keeper transport)".into());
        let mut response = match request {
            Request::Ack(seq) => {
                let mut request = self
                    .agent
                    .post(format!("{}/v1/ack_message", self.url))
                    .header("Accept", "application/json");
                if let Some(token) = &self.authorization {
                    request = request.header("Authorization", token.as_str());
                }
                request.send_json(json!({"seq": seq})).map_err(transport)?
            }
            Request::Messages(query) => {
                let mut request = self
                    .agent
                    .get(format!("{}/v1/messages", self.url))
                    .header("Accept", "application/json");
                if let Some(token) = &self.authorization {
                    request = request.header("Authorization", token.as_str());
                }
                for (key, value) in query {
                    request = request.query(key, value);
                }
                request.call().map_err(transport)?
            }
        };
        let status = response.status().as_u16();
        let raw = response
            .body_mut()
            .read_to_vec()
            .map_err(|_| Failure::Transport("malformed keeper response".into()))?;
        let body = serde_json::from_slice::<Value>(&raw);
        if (200..300).contains(&status) {
            return if raw.is_empty() {
                Ok(json!({}))
            } else {
                body.map_err(|_| Failure::Transport("malformed keeper response".into()))
            };
        }
        let fallback = format!("http_{status}");
        let (code, detail) = match &body {
            Ok(value) => (
                value["error"].as_str().unwrap_or(&fallback),
                value["msg"].as_str().unwrap_or("").to_owned(),
            ),
            Err(_) => (
                fallback.as_str(),
                String::from_utf8_lossy(&raw).into_owned(),
            ),
        };
        if status >= 500 || matches!(code, "skew" | "msg_rate_limited" | "replay_window_full") {
            return Err(Failure::Transport(format!("keeper unavailable ({code})")));
        }
        let detail: String = detail
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(96)
            .collect();
        Err(Failure::Refused(if detail.is_empty() {
            code.into()
        } else {
            format!("{code}: {detail}")
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fleet_msg_endpoint_parity() {
        let vectors: Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/fleet-msg-endpoints.json"
        ))
        .unwrap();
        let inventory = inventory(vectors["inventory"].clone(), "local").unwrap();
        for case in vectors["cases"].as_array().unwrap() {
            let identity = case["target"].as_str().unwrap();
            let host = inventory.host_for(identity);
            let endpoints = endpoints(&inventory, &case["status"]);
            let url = endpoints.get(host);
            assert_eq!(
                url.map(String::as_str),
                case["url"].as_str(),
                "{}",
                case["name"]
            );
            let accepted = url.is_some_and(|url| {
                identity_ok(
                    &case["health"],
                    inventory
                        .hosts
                        .iter()
                        .filter(|entry| endpoints.get(&entry.host) == Some(url)),
                )
            });
            assert_eq!(Some(accepted), case["accept"].as_bool(), "{}", case["name"]);
        }
    }
}
