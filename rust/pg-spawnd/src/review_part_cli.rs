//! Dispatch a multi-family split review through the running review supervisor.
use serde_json::{json, Value};
use std::io::{Read, Write};

/// Read a scoped dispatch request on stdin and print the durable seat envelope.
pub(crate) fn run(out: &mut dyn Write) -> Result<(), String> {
    let mut input = Vec::new();
    std::io::stdin()
        .take(8 * 1024 * 1024)
        .read_to_end(&mut input)
        .map_err(|e| e.to_string())?;
    let args: serde_json::Map<String, Value> =
        serde_json::from_slice(&input).map_err(|e| e.to_string())?;
    let response = dispatch(args)?;
    serde_json::to_writer(&mut *out, &response).map_err(|e| e.to_string())?;
    writeln!(out).map_err(|e| e.to_string())
}

#[cfg(unix)]
fn dispatch(args: serde_json::Map<String, Value>) -> Result<Value, String> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
        .map_err(|e| e.to_string())?;
    runtime.block_on(async {
        let path = crate::transport_unix::resolve_socket_path(None)?;
        let stream = crate::transport_unix::connect(&path).await?;
        let mut stream = BufReader::new(stream);
        let initialize = json!({"jsonrpc":"2.0","id":1,"method":"initialize",
            "params":{"protocolVersion":"2025-03-26","capabilities":{},
                "clientInfo":{"name":"plangraph-review","version":"1"}}});
        stream
            .write_all(format!("{initialize}\n").as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        let mut line = String::new();
        stream
            .read_line(&mut line)
            .await
            .map_err(|e| e.to_string())?;
        let initialized: Value = serde_json::from_str(&line).map_err(|e| e.to_string())?;
        if initialized["id"] != 1 || initialized["result"].is_null() {
            return Err("review supervisor did not initialize".into());
        }
        let notify = json!({"jsonrpc":"2.0","method":"notifications/initialized"});
        let call = json!({"jsonrpc":"2.0","id":2,"method":"tools/call",
            "params":{"name":"plangraph_agent_spawn","arguments":args}});
        stream
            .write_all(format!("{notify}\n{call}\n").as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        loop {
            line.clear();
            if stream
                .read_line(&mut line)
                .await
                .map_err(|e| e.to_string())?
                == 0
            {
                return Err("review supervisor closed without a receipt".into());
            }
            let response: Value = serde_json::from_str(&line).map_err(|e| e.to_string())?;
            if response["id"] != 2 {
                continue;
            }
            if let Some(error) = response["error"]["message"].as_str() {
                return Err(error.to_owned());
            }
            let body = response["result"]["content"][0]["text"]
                .as_str()
                .ok_or("review supervisor returned no receipt")?;
            return serde_json::from_str(body).map_err(|e| e.to_string());
        }
    })
}

#[cfg(not(unix))]
fn dispatch(_args: serde_json::Map<String, Value>) -> Result<Value, String> {
    Err("split review dispatch requires a Unix review supervisor".into())
}
