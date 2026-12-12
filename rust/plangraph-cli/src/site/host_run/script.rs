//! Render the script that owns one remote worktree and bundle.

use super::super::config::HostRun;
use super::CLIENT_STREAM_FD;

/// Single-quoted for a POSIX shell.
pub fn sh_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// A configured remote value goes inside double quotes so `$HOME` expands; refuse anything
/// that could end the quotes or start a command substitution.
fn remote_value(key: &str, value: &str) -> Result<String, String> {
    if value.is_empty() || value.contains(['"', '`', '\\', '\n', '\r']) || value.contains("$(") {
        return Err(format!(
            "site config host_run.{key} has characters host-run refuses"
        ));
    }
    Ok(format!("\"{value}\""))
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

/// The script the host's shell reads on stdin.
pub fn script(cfg: &HostRun, plan: &Plan) -> Result<String, String> {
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
    s += &format!("W={work}\n");
    s += &format!(
        "git worktree add -q --detach \"$W\" {}\n",
        sh_quote(plan.git_ref)
    );
    // The SSH output can vanish before the shell prints the cancelled step's status.
    s += "cleanup_host_run() {\nset +e\nif [ -n \"$L\" ]; then rm -f \"$L\"; fi\ncd \"$HOME\"\n";
    s += &format!("git -C {root} worktree remove --force \"$W\"\n");
    if let Some(bundle) = plan.bundle {
        s += &format!("git -C {root} update-ref -d {}\n", sh_quote(plan.git_ref));
        s += &format!("rm -f {}\n", sh_quote(bundle));
    }
    s += "}\nL=\ntrap cleanup_host_run EXIT\ntrap 'exit 1' PIPE\ncd \"$W\"\nset +e\n";
    s += &format!("export CARGO_TARGET_DIR={target} PATH=\"{path}$PATH\"\n");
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
    s += "cleanup_host_run\ntrap - EXIT\n";
    s += &format!(
        "echo \"host-run done commands={} failed=$fails\"\n[ \"$fails\" = 0 ]\n",
        plan.commands.len()
    );
    Ok(s)
}
