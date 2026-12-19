//! Check the GO, record rollout evidence and run the Keeper close job for the project.
use super::{keeper, resume, Finish, Host, Landed};
use crate::land::go_statement;
use std::process::Command;

/// Require a literal Keeper head before publishing evidence, then check the row against Git.
pub(super) fn check_go(
    f: &Finish,
    host: &mut dyn Host,
    landed: &Landed,
    decision: u64,
    cell: &str,
) -> Result<Option<&'static str>, String> {
    let recorded = go_statement::statement(cell)
        .and_then(|statement| go_statement::binding(statement, &landed.slug));
    let blocked = (landed.repo_head != landed.head
        || recorded.is_some_and(|(_, head)| head != landed.head))
    .then_some("Keeper closure requires a literal GO head matching the forge and local history");
    if let Some(reason) = blocked.filter(|_| f.apply) {
        return Err(format!("D-{decision}: {reason}"));
    }
    let answer = host
        .run(keeper(
            &f.keeper_router,
            &[
                "go-row",
                "check",
                "--repo",
                &f.repo.to_string_lossy(),
                "--head",
                &landed.repo_head,
                "--exclude",
                &landed.previous_main,
                "--row",
                cell,
            ],
        ))
        .unwrap_or_else(|refusal| refusal);
    if answer.trim() != "accept" {
        return Err(format!(
            "go-row check refused D-{decision}: {}",
            answer.trim()
        ));
    }
    Ok(blocked)
}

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
    if failed {
        return Err(lines.join("\n"));
    }
    let output = close_project(host, project).map_err(|error| {
        lines.push(format!("FAIL merge-close {project}: {error}"));
        lines.join("\n")
    })?;
    lines.extend(output.lines().map(str::to_owned));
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
