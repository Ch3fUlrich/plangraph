use crate::common::{ChildGuard, McpClient, TempDir};
use serde_json::{json, Value};
pub struct Fixture {
    pub state: TempDir,
    _guard: ChildGuard,
    client: McpClient,
}
impl Fixture {
    pub fn new(command: &str, stdin: Value, extra: &[&str]) -> Self {
        Self::configured(command, stdin, extra, false, "launch", None)
    }
    #[allow(dead_code)]
    pub fn with_launch_scratch(command: &str, stdin: Value, extra: &[&str]) -> Self {
        Self::configured(command, stdin, extra, false, "launch-adapter", None)
    }
    #[allow(dead_code)]
    pub fn missing_launch() -> Self {
        Self::configured("", Value::Null, &[], true, "launch", None)
    }
    /// Install a fake Muse CLI only in the fixture supervisor's PATH.
    #[allow(dead_code)]
    pub fn with_muse(script: &str) -> Self {
        Self::configured(
            "exit 1",
            json!("review"),
            &[],
            false,
            "launch",
            Some(script),
        )
    }
    fn configured(
        command: &str,
        stdin: Value,
        extra: &[&str],
        missing: bool,
        launcher: &str,
        muse: Option<&str>,
    ) -> Self {
        let state = TempDir::new();
        let route = state.path().join("route");
        let launch = state.path().join(launcher);
        let plan =
            json!({"legs":[],"first_leg":{"id":"leg","harness":"h","model":"m","family":"f"}});
        let secret = ["private", "-", "credential"].concat();
        let stdin = stdin.as_str().unwrap_or("fixture prompt");
        let spec = json!({"argv":["/bin/sh","-c",command],"cwd":state.path(),"env":{"API_TOKEN":secret},"prompt":stdin,"stdin":stdin,"warnings":["warning"],"events":[{"event":"adapter"}]});
        for (path, body) in [
            (&route, format!("printf '%s' '{plan}'")),
            (
                &launch,
                format!(
                    "cat > '{}/request'\nprintf '%s' '{spec}'",
                    state.path().display()
                ),
            ),
        ] {
            pg_worker_core::executable_test_support::write_executable(
                path,
                format!("#!/bin/sh\n{body}\n"),
            );
        }
        let socket = state.path().join("socket");
        let mut cmd = std::process::Command::new(crate::binary::spawnd());
        cmd.args(["serve", "--no-scope", "--socket"])
            .arg(&socket)
            .arg("--state")
            .arg(state.path())
            .args(extra)
            // Keep dispatch non-blocking probes valid even on a multi-thread runtime.
            .env("TOKIO_WORKER_THREADS", "1")
            .env("PG_SPAWND_ADAPTER", route)
            .env("PG_SPAWND_LAUNCH_CMD", launch);
        if let Some(script) = muse {
            let policy = state.path().join("route-policy.json");
            std::fs::write(&policy, r#"{"paused_harnesses":{}}"#).unwrap();
            cmd.env("PLANGRAPH_ROUTE_POLICY", policy);
            let bin = state.path().join("bin");
            std::fs::create_dir(&bin).unwrap();
            pg_worker_core::executable_test_support::write_executable(bin.join("muse"), script);
            let path = std::env::var_os("PATH").unwrap_or_default();
            cmd.env(
                "PATH",
                std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&path)))
                    .unwrap(),
            );
        }
        if missing {
            cmd.env_remove("PG_SPAWND_LAUNCH_CMD")
                .env("PG_SPAWND_PYTHON", state.path().join("missing"));
        }
        let child = cmd.spawn().unwrap();
        let guard = ChildGuard { child };
        let mut client = McpClient::connect(&socket);
        client.initialize();
        Self {
            state,
            _guard: guard,
            client,
        }
    }
    pub fn call(&mut self, verb: &str, args: Value) -> Value {
        self.client.request(
            "tools/call",
            json!({"name":format!("plangraph_agent_{verb}"),"arguments":args}),
        )
    }
    pub fn spawn(&mut self, wait: f64) -> Value {
        self.call(
            "spawn",
            json!({"prompt":"verbatim\nprompt","card":{"x":1},"wait_seconds":wait,"verbose":true}),
        )
    }
}
pub fn payload(reply: Value) -> Value {
    serde_json::from_str(
        reply["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("{reply}")),
    )
    .unwrap()
}
