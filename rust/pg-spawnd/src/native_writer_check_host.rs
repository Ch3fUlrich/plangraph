//! Dispatch the writer's shared checks and transport their exact-head receipt.
use super::{output, Host, Path, Value, PIN_ENV};
use serde_json::json;
use std::{
    process::{Command, Output},
    time::Duration,
};

/// Run the writer check in a bounded process group while keeping its Cargo environment.
pub(super) fn run_local_check(command: &mut Command, budget: Duration) -> std::io::Result<Output> {
    pg_worker_core::host_command::capture_task(command, budget)
}

impl Host {
    /// Resolve the registered repository before querying the shared placement policy.
    pub(super) fn choose_check_host(
        &self,
        writer: &str,
        exclude: Option<&str>,
    ) -> Result<Value, String> {
        let path = crate::worker_liveness::registry_path()?;
        let registry =
            pg_worker_core::hosts::HostRegistry::load(&path).map_err(|error| error.to_string())?;
        let local = registry.self_host();
        if registry
            .resolve(writer)
            .is_none_or(|host| host.id != local.id)
        {
            return Err("writer host does not match the local fleet registry".into());
        }
        let checkout = self
            .repo
            .canonicalize()
            .map_err(|error| error.to_string())?;
        let (repo, _) = local
            .repos
            .iter()
            .find(|(_, entry)| {
                Path::new(&entry.root)
                    .canonicalize()
                    .is_ok_and(|root| root == checkout)
            })
            .ok_or("writer repository is not in the fleet registry")?;
        let mut command = self.command("plangraph");
        command
            .args(["fast-checks", "--dispatch", "--registry"])
            .arg(path)
            .args(["--repo", repo, "--writer-state"])
            .arg(&self.state)
            .current_dir(&self.cwd);
        if let Some(exclude) = exclude {
            let eligible = registry
                .hosts
                .iter()
                .filter(|host| host.id != exclude && (host.id == local.id || host.remote_placement))
                .map(|host| host.id.as_str())
                .collect::<Vec<_>>()
                .join(",");
            if eligible.is_empty() {
                return Err("no other dispatch candidates enabled".into());
            }
            command.args(["--hosts", &eligible]);
        }
        self.apply_cargo_target(&mut command)?;
        let decision = output(&mut command)?;
        let decision: Value = serde_json::from_str(&decision).map_err(|error| error.to_string())?;
        let host = decision["host"]
            .as_str()
            .and_then(|id| registry.resolve(id))
            .ok_or("placement selected an unknown host")?;
        if exclude == Some(host.id.as_str()) {
            return Err("placement selected the excluded host".into());
        }
        let reason = decision["reason"]
            .as_str()
            .ok_or("placement reason missing")?;
        let remote = (host.id != local.id).then_some(host.id.as_str());
        Ok(json!({"host":host.id, "reason":reason, "remote":remote}))
    }

    /// Keep the worker as fallback when fleet placement cannot make a decision.
    pub(super) fn check_placement(&self, record: &Value) -> Value {
        let writer = record["host"].as_str().unwrap_or("local");
        self.choose_check_host(writer, None).unwrap_or_else(|error| {
            json!({"host":writer, "reason":format!("writer fallback: {error}"), "remote":null})
        })
    }

    /// Run the shared checks on the chosen host, then export only a passing receipt.
    pub(super) fn remote_fast_checks(
        &self,
        host: &str,
        head: &str,
        previous: Option<&str>,
    ) -> Result<Output, String> {
        let base = self.git(&["rev-parse", "--verify", "refs/remotes/origin/main"])?;
        let writer_base = self.git(&["rev-parse", "--verify", &self.base_pin()])?;
        let oid = |value: &str| {
            matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
        };
        if !oid(head) || !oid(&base) || !oid(&writer_base) {
            return Err("host-run fast checks require full commit IDs".into());
        }
        let previous = previous.unwrap_or("[]").replace('\'', "'\\''");
        let remote_command = format!(
            "test \"$(git rev-parse HEAD)\" = {head} && PG_FAST_CHECK_PREVIOUS_RED='{previous}' PLANGRAPH_CARGO_TARGET_DIR=\"$CARGO_TARGET_DIR\" plangraph fast-checks --owned-worktree --retry-unchanged --retry-base {writer_base} --base {base} && plangraph fast-checks --export-stamp {head}"
        );
        let run_key = format!("{}-{}-{}", self.run_id, &head[..12], std::process::id());
        self.command("plangraph")
            .args([
                "host-run",
                "--host",
                host,
                "--run-key",
                &run_key,
                "--full-output",
            ])
            .arg(&self.cwd)
            .arg(remote_command)
            .env_remove(PIN_ENV)
            .env_remove("CARGO_BUILD_BUILD_DIR")
            .output()
            .map_err(|error| error.to_string())
    }
}

/// Decode the single receipt line without accepting an output for any other head.
pub(super) fn transported_receipt(stdout: &str, head: &str) -> Result<String, String> {
    let mut rows = stdout
        .lines()
        .filter_map(|line| line.strip_prefix("PG_FAST_CHECK_RECEIPT "));
    let encoded = rows
        .next()
        .ok_or("remote fast checks returned no receipt")?;
    if rows.next().is_some() {
        return Err("remote fast checks returned multiple receipts".into());
    }
    let receipt: String = serde_json::from_str(encoded).map_err(|error| error.to_string())?;
    if !receipt.starts_with(&format!("head {head}\n"))
        || !pg_worker_core::fast_check_stamp::text_is_green(&receipt, head)
    {
        return Err(format!("invalid remote receipt for {head}"));
    }
    Ok(receipt)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn local_fast_check_exits_when_the_writer_budget_expires() {
        let error = run_local_check(
            Command::new("sh").args(["-c", "sleep 1"]),
            Duration::from_millis(40),
        )
        .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
    }

    /// An imported receipt must be green and must cover the head the writer will publish.
    #[test]
    fn transported_fast_check_receipt_rejects_another_head() {
        let head = "a".repeat(40);
        let other = "b".repeat(40);
        let check = pg_worker_core::fast_check_stamp::Check {
            label: "fmt".into(),
            rc: 0,
            seconds: 0.0,
        };
        let receipt = pg_worker_core::fast_check_stamp::render(&head, &[check]);
        let output = format!(
            "host output\nPG_FAST_CHECK_RECEIPT {}\n",
            serde_json::to_string(&receipt).unwrap()
        );
        assert_eq!(transported_receipt(&output, &head).unwrap(), receipt);
        assert!(transported_receipt(&output, &other).is_err());
    }
}
