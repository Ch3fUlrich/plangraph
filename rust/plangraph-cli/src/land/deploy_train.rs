//! `land-train deploy-train --base SHA --merge SHA --train-head SHA [--repo DIR] [--state-dir DIR]
//! [--plan FILE] [--go-evidence FILE]`: the deploy step of a train settlement (TRAIN-SETTLE-RUNS-DEPLOY-APPLY),
//! run after the merge is verified and before the train's items close.
//!
//! It plans the landed range (`merge^1..merge` when the merge is a commit of its own, else `base..merge`),
//! or adopts the saved preflight plan from `--plan` / `PG_LAND_DEPLOY_PLAN`, saves the plan beside its state
//! under the state directory, and runs `deploy-apply` on it. A rerun reads that saved plan and its state.
//! `PG_LAND_DEPLOY=apply` requires protected GO evidence (`--go-evidence` / `PG_LAND_DEPLOY_GO_EVIDENCE`)
//! binding the plan, with `PG_LAND_DEPLOY_HOSTS` (or site config `paths.hosts`),
//! `PG_LAND_DEPLOY_ROLE_HOSTS` (`host=role+role,...`, else the registry's `PG_HOST_ROLES`) and
//! `PG_LAND_DEPLOY_ROW_CMD` (else `PG_LAND_KEEPER_L1` `evidence {key} --kind deploy --ref {ref}`); a failed
//! first run fails the step. `PG_LAND_DEPLOY=off` skips it. Anything else is the dry run, which reports a
//! failure but never fails the settlement.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[path = "deploy_train_handoff.rs"]
mod handoff;
#[path = "deploy_sequence.rs"]
pub mod sequence;

/// Where the plans and states of train deploys live.
fn default_state_dir() -> PathBuf {
    std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
        .unwrap_or_default()
        .join("plangraph/train-deploy")
}

type Flags = BTreeMap<String, String>;

/// The flags of the plan and the apply of one train deploy; `env` reads a setting.
pub fn step_flags(
    flags: &Flags,
    apply: bool,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<(Flags, Flags), String> {
    let need = |k: &str| {
        flags
            .get(k)
            .cloned()
            .ok_or_else(|| format!("deploy-train: missing --{k}"))
    };
    let (merge, head) = (need("merge")?, need("train-head")?);
    let base = if merge == head {
        need("base")?
    } else {
        format!("{merge}^1")
    };
    let dir = flags
        .get("state-dir")
        .map(PathBuf::from)
        .unwrap_or_else(default_state_dir);
    let file = |ext: &str| {
        dir.join(format!("{merge}.{ext}"))
            .to_string_lossy()
            .into_owned()
    };
    let repo = flags.get("repo").cloned().unwrap_or_else(|| ".".into());
    let mut plan = BTreeMap::from([
        ("repo".to_owned(), repo.clone()),
        ("base".to_owned(), base),
        ("head".to_owned(), merge.clone()),
        ("plan-out".to_owned(), file("plan.json")),
    ]);
    let mode = if apply { "apply" } else { "dry-run" };
    let mut run = BTreeMap::from([
        ("plan".to_owned(), file("plan.json")),
        ("state".to_owned(), file("state.json")),
        ("landed-head".to_owned(), merge),
        ("repo".to_owned(), repo),
        ("mode".to_owned(), mode.to_owned()),
    ]);
    let hosts = env("PG_LAND_DEPLOY_HOSTS").or_else(|| {
        crate::site::config::resolve_hosts_path(&env)
            .filter(|p| p.is_file())
            .map(|p| p.display().to_string())
    });
    if let Some(hosts) = hosts {
        plan.insert("hosts".into(), hosts.clone());
        run.insert("hosts".into(), hosts);
    }
    if let Some(roles) = env("PG_LAND_DEPLOY_ROLE_HOSTS") {
        plan.insert("role-hosts".into(), roles);
    }
    let row_cmd = env("PG_LAND_DEPLOY_ROW_CMD").or_else(|| {
        env("PG_LAND_KEEPER_L1")
            .map(|cmd| format!("{cmd} evidence {{key}} --kind deploy --ref {{ref}}"))
    });
    if let Some(cmd) = row_cmd {
        run.insert("row-cmd".into(), cmd);
    }
    if let Some(go) = flags
        .get("go-evidence")
        .cloned()
        .or_else(|| env("PG_LAND_DEPLOY_GO_EVIDENCE"))
    {
        run.insert("go-evidence".into(), go);
    }
    Ok((plan, run))
}

pub(super) fn run_cli(flags: &BTreeMap<String, String>) -> Result<Vec<String>, String> {
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
    let mode = env("PG_LAND_DEPLOY").unwrap_or_default();
    if mode == "off" {
        return Ok(vec!["deploy: off (PG_LAND_DEPLOY=off)".into()]);
    }
    let apply = mode == "apply";
    let result = step_flags(flags, apply, &env).and_then(|(plan, run)| {
        let handoff = flags
            .get("rollout-handoff")
            .cloned()
            .or_else(|| env("PG_LAND_ROLLOUT_HANDOFF"))
            .map(|config| {
                let revision = |key| {
                    flags
                        .get(key)
                        .map(String::as_str)
                        .ok_or_else(|| format!("rollout handoff needs --{key}"))
                };
                handoff::verify(
                    Path::new(&config),
                    Path::new(&run["repo"]),
                    revision("base")?,
                    revision("train-head")?,
                    revision("merge")?,
                    apply,
                )
            })
            .transpose()?;
        let plan_path = Path::new(&run["plan"]);
        let state_path = Path::new(&run["state"]);
        if let Some(dir) = plan_path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        let _lock =
            crate::atomic::lock(plan_path).map_err(|e| format!("{}: {e}", plan_path.display()))?;
        let exists = |path: &Path| {
            crate::atomic::regular(path)
                .and_then(|()| path.try_exists())
                .map_err(|e| format!("{}: {e}", path.display()))
        };
        let mut lines = if exists(plan_path)? {
            Vec::new()
        } else {
            if exists(state_path)? {
                return Err(format!(
                    "state exists but saved plan is missing: {}",
                    plan_path.display()
                ));
            }
            if let Some(saved) = flags
                .get("plan")
                .cloned()
                .or_else(|| env("PG_LAND_DEPLOY_PLAN"))
            {
                let bytes = std::fs::read(&saved).map_err(|e| format!("{saved}: {e}"))?;
                let parsed: super::deploy::DeployPlan =
                    serde_json::from_slice(&bytes).map_err(|e| format!("{saved}: {e}"))?;
                let canonical = serde_json::to_vec_pretty(&parsed).map_err(|e| e.to_string())?;
                crate::atomic::write(plan_path, &canonical)
                    .map_err(|e| format!("{}: {e}", plan_path.display()))?;
                vec![format!("deploy plan sha256 {}", parsed.sha256()?)]
            } else {
                super::deploy_plan_cli::run_cli(&plan, &|| crate::base_fresh::python_command(None))?
            }
        };
        let applied = super::deploy_apply::run_cli(&run)?;
        if let Some(line) = handoff {
            lines.insert(0, line);
        }
        for line in applied {
            if !lines.contains(&line) {
                lines.push(line);
            }
        }
        Ok(lines)
    });
    match result {
        Err(e) if !apply => Ok(vec![format!(
            "deploy dry run failed (settlement goes on): {e}"
        )]),
        other => other,
    }
}
