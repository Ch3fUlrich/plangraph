//! Read-only systemd queries shared by deploy status and train host readback.
use super::Scope;
use std::collections::BTreeMap;
use std::process::Command;

const SHOW_PROPERTIES: &str = "LoadState,ActiveState,NeedDaemonReload,FragmentPath,InvocationID,Result,ExecMainStatus,ExecMainStartTimestampMonotonic,ExecMainExitTimestampMonotonic";

pub trait Systemctl {
    /// Read the properties of one installed unit from its manager.
    fn show(&self, scope: Scope, unit: &str) -> Result<String, String>;
}

pub struct HostSystemctl;

impl Systemctl for HostSystemctl {
    fn show(&self, scope: Scope, unit: &str) -> Result<String, String> {
        let mut command = Command::new("systemctl");
        if scope == Scope::User {
            command.arg("--user");
        }
        let output = command
            .args(["show", "-p", SHOW_PROPERTIES, "--", unit])
            .output()
            .map_err(|err| format!("systemctl show {unit}: {err}"))?;
        if !output.status.success() {
            return Err(format!("systemctl show {unit}: {}", output.status));
        }
        String::from_utf8(output.stdout).map_err(|err| format!("systemctl show {unit}: {err}"))
    }
}

pub(crate) struct Properties<'a>(BTreeMap<&'a str, &'a str>);

impl<'a> Properties<'a> {
    pub(crate) fn parse(text: &'a str) -> Self {
        Self(
            text.lines()
                .filter_map(|line| line.split_once('='))
                .collect(),
        )
    }

    pub(crate) fn get(&self, key: &str) -> Option<&'a str> {
        self.0
            .get(key)
            .map(|value| value.trim())
            .filter(|value| !value.is_empty() && *value != "n/a")
    }
}
