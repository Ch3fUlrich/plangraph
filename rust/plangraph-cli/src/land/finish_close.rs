//! Record rollout evidence, then run the Keeper close job for the project.
use super::{keeper, resume, Finish, Host};
use std::process::Command;

/// Attach deploy evidence to the open train keys and run a single automatic close pass.
pub(super) fn record_and_close(
    f: &Finish,
    host: &mut dyn Host,
    project: &str,
    keys: &[String],
    mut lines: Vec<String>,
) -> Result<Vec<String>, String> {
    if keys.is_empty() {
        return Ok(lines);
    }
    let evidence_keys = if f.deploys.is_empty() { &[] } else { keys };
    let mut failed = false;
    for key in evidence_keys {
        let evidence = match resume::key_done(f, host, key) {
            Ok(true) => Ok(format!("already done {key}")),
            Ok(false) => record_deploy(f, host, key),
            Err(error) => Err(error),
        };
        failed |= evidence.is_err();
        lines.push(evidence.unwrap_or_else(|e| format!("FAIL {key}: {e}")));
    }
    match close_project(host, project) {
        Ok(output) => lines.extend(output.lines().map(str::to_owned)),
        Err(error) => {
            failed = true;
            lines.push(format!("FAIL merge-close {project}: {error}"));
        }
    }
    if failed {
        return Err(lines.join("\n"));
    }
    Ok(lines)
}

/// Record deploy evidence for one key using the L1 principal.
fn record_deploy(f: &Finish, host: &mut dyn Host, key: &str) -> Result<String, String> {
    for deploy in &f.deploys {
        let reference = deploy.to_string();
        host.run(keeper(
            &f.keeper_l1,
            &["evidence", key, "--kind", "deploy", "--ref", &reference],
        ))
        .map_err(|e| format!("deploy evidence: {e}"))?;
    }
    Ok(format!("deploy evidence {key}: {}", f.deploys.len()))
}

/// Run the standing close job with the system Keeper credentials.
fn close_project(host: &mut dyn Host, project: &str) -> Result<String, String> {
    let mut command = Command::new(std::env::current_exe().map_err(|e| e.to_string())?);
    command.args(["merge-close", "--project", project]);
    host.run(command)
}
