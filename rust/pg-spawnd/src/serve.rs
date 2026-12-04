//! `pg-spawnd serve`: local MCP server with health and shared record readers.
//! One supervisor is shared across every connection.

use pg_worker_core::run::supervisor::{Supervisor, SupervisorCfg};
use rmcp::model::{
    CallToolRequestParams, CallToolResult, Implementation, InitializeResult, ListToolsResult,
    PaginatedRequestParams, ServerCapabilities, ServerInfo,
};
use rmcp::service::{MaybeSendFuture, RequestContext};
use rmcp::{ErrorData as McpError, RoleServer, ServerHandler};
use std::future::Future;
use std::sync::Arc;

pub(crate) struct SpawndServer {
    state: std::path::PathBuf,
    host: String,
    runs: Arc<crate::runs::Runs>,
}

impl ServerHandler for SpawndServer {
    fn get_info(&self) -> ServerInfo {
        InitializeResult::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("pg-spawnd", env!("CARGO_PKG_VERSION")))
    }

    fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<ListToolsResult, McpError>> + MaybeSendFuture + '_ {
        std::future::ready(Ok(crate::tools::list_tools()))
    }

    fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<CallToolResult, McpError>> + MaybeSendFuture + '_ {
        let state = self.state.clone();
        let host = self.host.clone();
        let runs = self.runs.clone();
        async move {
            tokio::task::spawn_blocking(move || {
                crate::tools::dispatch(&request, &state, &host, Some(&runs))
            })
            .await
            .map_err(|_| McpError::internal_error("tool task failed", None))?
        }
    }
}

fn runtime() -> Result<tokio::runtime::Runtime, String> {
    tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
        .map_err(|e| e.to_string())
}

/// Construct daemon ownership before the same supervisor starts on either platform.
fn daemon_slot_binding(
    state: &std::path::Path,
    reconcile_on: bool,
) -> Result<Option<pg_worker_core::run::slot_bind::SlotBindCfg>, String> {
    if !reconcile_on {
        return Ok(None);
    }
    let pid = std::process::id();
    #[cfg(target_os = "linux")]
    let start =
        pg_worker_core::run::group_unix::proc_start_time(std::path::Path::new("/proc"), pid);
    #[cfg(windows)]
    let start = pg_worker_core::run::group_windows::creation_time(pid);
    #[cfg(not(any(target_os = "linux", windows)))]
    let start: Option<u64> = None;
    slot_bind_cfg(state, reconcile_on, start.map(|start| (pid, start)))
}

fn slot_bind_cfg(
    state: &std::path::Path,
    reconcile_on: bool,
    daemon: Option<(u32, u64)>,
) -> Result<Option<pg_worker_core::run::slot_bind::SlotBindCfg>, String> {
    use pg_worker_core::{hosts::Role, run::slot_bind::SlotBindCfg, slots::SlotClass};
    if !reconcile_on {
        return Ok(None);
    }
    let (pid, start) = daemon.ok_or("slot bind: daemon start time unreadable")?;
    Ok(Some(SlotBindCfg {
        slots_dir: state.into(),
        daemon_pid: pid,
        daemon_start_time: start,
        role: Role::Implement,
        class: SlotClass::Other,
        repo_id: "pg-spawnd".into(),
        reservation_mb: 0,
    }))
}

fn prepare_supervisor(
    state: &std::path::Path,
    mut cfg: SupervisorCfg,
) -> Result<(crate::reconcile_serve::Guard, Arc<Supervisor>), String> {
    pg_worker_core::run::lifecycle::recover(state).map_err(|error| error.to_string())?;
    cfg.run.state_dir = state.into();
    let recovery = crate::reconcile_serve::configured(state)?;
    cfg.slot_bind = daemon_slot_binding(state, recovery.owns_reconciliation())?;
    crate::round_replan_ports::start(state.into());
    let supervisor = Arc::new(Supervisor::new(cfg).map_err(|e| e.to_string())?);
    Ok((recovery, supervisor))
}

/// Serve MCP connections until the process is killed.
#[cfg(unix)]
pub(crate) fn run(
    socket: Option<String>,
    state: std::path::PathBuf,
    cfg: SupervisorCfg,
) -> Result<(), String> {
    let host = cfg.run.host.clone();
    let (_recovery, supervisor) = prepare_supervisor(&state, cfg)?;
    let path = crate::transport_unix::resolve_socket_path(socket.as_deref())?;
    runtime()?.block_on(serve_unix(&path, state, supervisor, host))
}

#[cfg(unix)]
async fn serve_unix(
    path: &std::path::Path,
    state: std::path::PathBuf,
    supervisor: Arc<Supervisor>,
    host: String,
) -> Result<(), String> {
    let listener = crate::transport_unix::bind_listener(path)?;
    let runs = Arc::new(crate::runs::Runs::new(supervisor.clone()));
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let listener = tokio::net::UnixListener::from_std(listener).map_err(|e| e.to_string())?;
    loop {
        let (stream, _peer) = match listener.accept().await {
            Ok(pair) => pair,
            Err(e) if retryable_accept(&e) => {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                continue;
            }
            Err(e) => return Err(format!("accept failed: {e}")),
        };
        // Handshake failures (liveness probes that connect and close) are not
        // fatal to the server.
        spawn_session(stream, state.clone(), host.clone(), runs.clone());
    }
}

/// Serve MCP connections on the per-user named pipe until the process is killed.
#[cfg(windows)]
pub(crate) fn run(
    socket: Option<String>,
    state: std::path::PathBuf,
    cfg: SupervisorCfg,
) -> Result<(), String> {
    let host = cfg.run.host.clone();
    let (_recovery, supervisor) = prepare_supervisor(&state, cfg)?;
    if socket.is_some() {
        return Err("--socket is unsupported; use the per-user pg-spawnd pipe".into());
    }
    runtime()?.block_on(serve_windows(state, supervisor, host))
}

#[cfg(windows)]
async fn serve_windows(
    state: std::path::PathBuf,
    supervisor: Arc<Supervisor>,
    host: String,
) -> Result<(), String> {
    let mut first_instance = true;
    let runs = Arc::new(crate::runs::Runs::new(supervisor.clone()));
    loop {
        let server = crate::transport_windows::create_pipe_server(first_instance)?;
        first_instance = false;
        if server.connect().await.is_err() {
            continue;
        }
        spawn_session(server, state.clone(), host.clone(), runs.clone());
    }
}

fn spawn_session<S>(
    stream: S,
    state: std::path::PathBuf,
    host: String,
    runs: Arc<crate::runs::Runs>,
) where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        if let Ok(Ok(service)) = tokio::time::timeout(
            handshake_timeout(),
            rmcp::serve_server(SpawndServer { state, host, runs }, stream),
        )
        .await
        {
            let _ = service.waiting().await;
        }
    });
}

fn handshake_timeout() -> std::time::Duration {
    std::env::var("PG_SPAWND_CONNECT_TIMEOUT_MS")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|ms| *ms != u64::MAX)
        .map(std::time::Duration::from_millis)
        .unwrap_or(std::time::Duration::from_secs(10))
}

#[cfg(unix)]
fn retryable_accept(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::Interrupted
            | std::io::ErrorKind::WouldBlock
            | std::io::ErrorKind::ConnectionAborted
    ) || matches!(error.raw_os_error(), Some(23 | 24))
}

#[cfg(test)]
#[path = "serve_tests.rs"]
mod tests;
