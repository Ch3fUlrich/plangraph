//! Render the script that owns one remote worktree and bundle.

use super::super::config::HostRun;
use super::CLIENT_STREAM_FD;
use pg_worker_core::{host_profile::WORKTREE_POLICY, work_disks::WORKTREE_MOUNTS};
use std::collections::BTreeMap;

/// Single-quoted for a POSIX shell.
pub fn sh_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// A configured remote value goes inside double quotes so `$HOME` expands; refuse anything
/// that could end the quotes or start a command substitution.
pub(super) fn remote_value(key: &str, value: &str) -> Result<String, String> {
    if value.is_empty() || value.contains(['"', '`', '\\', '\n', '\r']) || value.contains("$(") {
        return Err(format!(
            "site config host_run.{key} has characters host-run refuses"
        ));
    }
    Ok(format!("\"{value}\""))
}

#[cfg(all(test, unix))]
mod drive_probe_tests {
    use super::super::remote_free_gb;

    /// The drive probe rejects an invalid configured path before using the remote shell.
    #[test]
    fn review_regression_drive_probe_validates_configured_path() {
        let dir = tempfile::tempdir().unwrap();
        let program = pg_worker_core::executable_test_support::write_ready_script(
            dir.path(),
            "fixture",
            "#!/bin/sh\nIFS= read -r script || exit 0\nprintf 'a b c 2097152 d\\n'\n",
        );
        let prefix = [program.to_string_lossy().into_owned()];
        assert_eq!(remote_free_gb(&prefix, "~/valid drive"), Some(2));
        assert_eq!(remote_free_gb(&prefix, "~/invalid\"drive"), None);
    }
}

pub struct Plan<'a> {
    pub root: &'a str,
    pub name: &'a str,
    /// Commit id or the ref the bundle is fetched into.
    pub git_ref: &'a str,
    /// Remote path of the uploaded bundle, when HEAD is not on the base ref.
    pub bundle: Option<&'a str>,
    pub commands: &'a [String],
    pub full_output: bool,
}

/// A profile's worktree configuration passed to the checkout resolver on the destination host.
pub(super) struct ManagedRoot<'a> {
    project: &'a str,
    mounts: &'a str,
    policy: &'a str,
}

impl<'a> ManagedRoot<'a> {
    /// Extract the same ordered mount list and policy used by the host units.
    pub(super) fn from_env(project: &'a str, env: &'a BTreeMap<String, String>) -> Option<Self> {
        Some(Self {
            project,
            mounts: env.get(WORKTREE_MOUNTS)?,
            policy: env.get(WORKTREE_POLICY)?,
        })
    }
}

/// The script the host's shell reads on stdin.
pub fn script(cfg: &HostRun, plan: &Plan) -> Result<String, String> {
    script_with_work_root(cfg, plan, None)
}

/// Render remote checkout creation using the host resolver when a worktree profile is available.
pub(super) fn script_with_work_root(
    cfg: &HostRun,
    plan: &Plan,
    managed: Option<ManagedRoot<'_>>,
) -> Result<String, String> {
    let (remote, branch) = cfg
        .base
        .split_once('/')
        .filter(|(r, b)| !r.is_empty() && !b.is_empty())
        .ok_or("site config host_run.base must be REMOTE/BRANCH")?;
    let work = remote_value(
        "work_dir",
        &format!("{}/host-run-{}", cfg.work_dir, plan.name),
    )?;
    let target = remote_value("target_dir", &cfg.target_dir)?;
    let mut path = String::new();
    for dir in &cfg.path_prepend {
        let quoted = remote_value("path_prepend", dir)?;
        path.push_str(quoted.trim_matches('"'));
        path.push(':');
    }
    // A profile checkout may start with $HOME, which the host's shell expands.
    let root = if plan.root.starts_with("$HOME/") {
        remote_value("checkout", plan.root)?
    } else {
        sh_quote(plan.root)
    };
    let mut s = String::from("set -e\n");
    s += &format!(
        "cd {root}\ngit fetch -q {} {}\n",
        sh_quote(remote),
        sh_quote(branch)
    );
    if let Some(bundle) = plan.bundle {
        s += &format!(
            "git fetch -q {} +HEAD:{}\n",
            sh_quote(bundle),
            sh_quote(plan.git_ref)
        );
    }
    // The SSH output can vanish before the shell prints the cancelled step's status.
    s += "cleanup_host_run() {\nset +e\ncleanup_rc=0\nif [ -n \"$L\" ]; then rm -f \"$L\"; fi\ncd \"$HOME\"\n";
    s += &format!(
        "if [ \"$created\" = 1 ]; then PATH=\"{path}$PATH\" plangraph work-root --detach {root} \"$W\" || cleanup_rc=$?; fi\n"
    );
    if let Some(bundle) = plan.bundle {
        s += &format!("git -C {root} update-ref -d {}\n", sh_quote(plan.git_ref));
        s += &format!("rm -f {}\n", sh_quote(bundle));
    }
    s += "return \"$cleanup_rc\"\n}\nL=\ncreated=0\ntrap cleanup_host_run EXIT\ntrap 'exit 1' PIPE\n";
    if let Some(managed) = managed {
        let mounts = remote_value("profile worktree mounts", managed.mounts)?;
        let policy = sh_quote(managed.policy);
        let project = sh_quote(managed.project);
        let name = sh_quote(&format!("host-run-{}", plan.name));
        s += &format!(
            "W=$(PATH=\"{path}$PATH\" {WORKTREE_MOUNTS}={mounts} {WORKTREE_POLICY}={policy} plangraph work-root --project {project} --kind runs)/{name}\n"
        );
    } else {
        s += &format!("W={work}\n");
    }
    s += &format!(
        "PATH=\"{path}$PATH\" plangraph work-root --attach {root} \"$W\" {}\ncreated=1\ncd \"$W\"\nset +e\n",
        sh_quote(plan.git_ref)
    );
    s += &format!("export CARGO_TARGET_DIR={target} PATH=\"{path}$PATH\"\n");
    s += "export PLANGRAPH_CARGO_TARGET_DIR=\"$CARGO_TARGET_DIR\"\n";
    s += "echo \"host-run HEAD $(git log --oneline -1)\"\nfails=0\nL=$(mktemp)\n";
    let read_output = if plan.full_output {
        "cat".into()
    } else {
        format!("tail -n {}", cfg.tail_lines)
    };
    for command in plan.commands {
        s += &format!(
            "echo {}\nplangraph host-run --build-step {} {} >\"$L\" 2>&1 {CLIENT_STREAM_FD}<&0 </dev/null\nrc=$?\n{read_output} \"$L\"\necho \"== rc=$rc\"\n[ \"$rc\" = 0 ] || fails=$((fails+1))\n",
            sh_quote(&format!("== {command}")),
            cfg.jobs,
            sh_quote(command),
        );
    }
    s += "cleanup_host_run || fails=$((fails+1))\ntrap - EXIT\n";
    s += &format!(
        "echo \"host-run done commands={} failed=$fails\"\n[ \"$fails\" = 0 ]\n",
        plan.commands.len()
    );
    Ok(s)
}
