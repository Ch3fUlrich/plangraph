//! `plangraph host-run [--host ID] CHECKOUT CMD...`: run shell commands against a local
//! checkout's HEAD on a registry host. A HEAD that is not on the base ref travels as a git
//! bundle of base..HEAD; the host checks it out in a disposable worktree beside its main
//! checkout, runs every command from the worktree root, prints each command's last lines and
//! exit code, removes the worktree and exits nonzero when any command failed. Host route,
//! WSL distribution and checkout root come from the host registry; the rest from the
//! `[host_run]` table of the site config.
use super::config::{expand, HostRun, SiteConfig};
use pg_worker_core::host_profile::{
    home_form, Drive,
    DriveRole::{Build, Worktree},
};
use pg_worker_core::hosts::{HostEntry, HostRegistry, Transport};
use pg_worker_core::{cargo_cache, cargo_pool, host_command};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const USAGE: &str =
    "usage: plangraph host-run [--host ID] [--run-key KEY] [--full-output] CHECKOUT CMD [CMD...]";

pub struct Request {
    pub host: Option<String>,
    pub run_key: Option<String>,
    pub full_output: bool,
    pub checkout: PathBuf,
    pub commands: Vec<String>,
}

pub fn parse(args: &[String]) -> Result<Request, String> {
    let (host, rest) = match args {
        [flag, id, rest @ ..] if flag == "--host" => (Some(id.clone()), rest),
        _ => (None, args),
    };
    let (run_key, rest) = match rest {
        [flag, key, rest @ ..] if flag == "--run-key" => {
            if key.is_empty()
                || key.len() > 80
                || !key.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
            {
                return Err("invalid host-run key".into());
            }
            (Some(key.clone()), rest)
        }
        _ => (None, rest),
    };
    let (full_output, rest) = match rest {
        [flag, rest @ ..] if flag == "--full-output" => (true, rest),
        _ => (false, rest),
    };
    match rest {
        [checkout, commands @ ..] if !commands.is_empty() && !checkout.starts_with('-') => {
            Ok(Request {
                host,
                run_key,
                full_output,
                checkout: checkout.into(),
                commands: commands.to_vec(),
            })
        }
        _ => Err(USAGE.into()),
    }
}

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

/// The worktree and bundle name: the checkout directory name, reduced to safe characters.
pub fn run_name(checkout: &Path) -> String {
    let base = checkout
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let name: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "._-".contains(c) {
                c
            } else {
                '-'
            }
        })
        .collect();
    if name.trim_matches(['.', '-']).is_empty() {
        "checkout".into()
    } else {
        name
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
    pub remove_bundle_ref: bool,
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
    s += &format!("W={work}\ngit worktree remove --force \"$W\" 2>/dev/null || true\n");
    s += &format!(
        "git worktree add -q --detach \"$W\" {}\ncd \"$W\"\nset +e\n",
        sh_quote(plan.git_ref)
    );
    s += &format!("export CARGO_TARGET_DIR={target} PATH=\"{path}$PATH\"\n");
    s += "echo \"host-run HEAD $(git log --oneline -1)\"\nfails=0\nL=$(mktemp)\n";
    let read_output = if plan.full_output {
        "cat".into()
    } else {
        format!("tail -n {}", cfg.tail_lines)
    };
    for command in plan.commands {
        s += &format!(
            "echo {}\nplangraph host-run --build-step {} {} >\"$L\" 2>&1\nrc=$?\n{read_output} \"$L\"\necho \"== rc=$rc\"\n[ \"$rc\" = 0 ] || fails=$((fails+1))\n",
            sh_quote(&format!("== {command}")),
            cfg.jobs,
            sh_quote(command),
        );
    }
    s += &format!("rm -f \"$L\"\ncd \"$HOME\"\ngit -C {root} worktree remove --force \"$W\"\n");
    if let Some(bundle) = plan.bundle {
        if plan.remove_bundle_ref {
            s += &format!("git -C {root} update-ref -d {}\n", sh_quote(plan.git_ref));
        }
        s += &format!("rm -f {}\n", sh_quote(bundle));
    }
    s += &format!(
        "echo \"host-run done commands={} failed=$fails\"\n[ \"$fails\" = 0 ]\n",
        plan.commands.len()
    );
    Ok(s)
}

/// Execute one host-run command with a shared target lease and the pool's CPU budget.
pub(super) fn build_step(limit: &str, script: &str) -> Result<i32, String> {
    let limit: usize = limit
        .parse()
        .map_err(|_| "host-run build limit is invalid")?;
    let primary = PathBuf::from(
        std::env::var_os("CARGO_TARGET_DIR").ok_or("host-run build target is missing")?,
    );
    let primary = std::path::absolute(primary).map_err(|error| error.to_string())?;
    std::fs::create_dir_all(&primary).map_err(|error| error.to_string())?;
    let _lease = cargo_cache::try_shared_lease(&primary)
        .map_err(|error| error.to_string())?
        .ok_or("host-run build target is exclusively leased")?;
    let mut command = Command::new("bash");
    command.args(["-c", script]);
    cargo_pool::configure_build_command(
        &mut command,
        &primary,
        cargo_pool::host_cores(),
        Some(limit),
    )
    .map_err(|error| error.to_string())?;
    let status = pg_worker_core::stall::spawn_retrying(&mut command)
        .and_then(|mut child| child.wait())
        .map_err(|error| error.to_string())?;
    Ok(status.code().unwrap_or(1))
}

/// How a command reaches the host: argv prefix before the remote program, empty for local.
pub fn route(host: &HostEntry) -> Result<Vec<String>, String> {
    if host.transport == Transport::Local {
        return Ok(Vec::new());
    }
    let destination = host
        .ssh_route()
        .ok_or_else(|| format!("host {} has no SSH route in the registry", host.id))?;
    let ssh = host_command::ssh(&destination).map_err(|e| e.to_string())?;
    let mut argv = vec![ssh.get_program().to_string_lossy().into_owned()];
    argv.extend(ssh.get_args().map(|a| a.to_string_lossy().into_owned()));
    if let Some(distro) = &host.wsl_distro {
        argv.extend(host_command::wsl_exec(distro, None).map_err(|e| e.to_string())?);
    }
    Ok(argv)
}

fn command(prefix: &[String], program: &[&str]) -> Command {
    let mut all: Vec<String> = prefix.to_vec();
    all.extend(program.iter().map(|s| s.to_string()));
    let mut command = Command::new(&all[0]);
    command.args(&all[1..]);
    command
}

fn git(checkout: &Path, args: &[&str]) -> Result<std::process::Output, String> {
    let mut c = Command::new("git");
    c.arg("-C").arg(checkout).args(args);
    host_command::isolate_git(&mut c);
    c.output().map_err(|e| format!("git: {e}"))
}

fn feed(mut command: Command, input: &[u8]) -> Result<i32, String> {
    let mut child = command
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot start the host shell: {e}"))?;
    child
        .stdin
        .take()
        .ok_or("no stdin")?
        .write_all(input)
        .map_err(|e| format!("cannot send to the host: {e}"))?;
    let status = child.wait().map_err(|e| e.to_string())?;
    Ok(status.code().unwrap_or(1))
}

/// GiB free on `path` of the host, measured there; `None` when the path is absent or unreadable.
fn remote_free_gb(prefix: &[String], path: &str) -> Option<u64> {
    let script = format!(
        "df -Pk -- \"{}\" 2>/dev/null | tail -n 1\n",
        home_form(path)
    );
    let mut child = command(prefix, &["bash", "-s"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    child.stdin.take()?.write_all(script.as_bytes()).ok()?;
    let out = child.wait_with_output().ok()?;
    let line = String::from_utf8_lossy(&out.stdout);
    let kib: u64 = line.split_whitespace().nth(3)?.parse().ok()?;
    Some(kib >> 20)
}

/// The running pick count of a host's role, kept in the state directory so round-robin rotates
/// across runs; it is advanced by this call.
fn next_cursor(home: &Path, host: &str, role: &str) -> u64 {
    let dir = crate::paths::state(home).join("host-profile-cursor");
    let file = dir.join(format!("{host}-{role}"));
    let current = std::fs::read_to_string(&file)
        .ok()
        .and_then(|text| text.trim().parse().ok())
        .unwrap_or(0);
    if std::fs::create_dir_all(&dir).is_ok() {
        let _ = std::fs::write(&file, (current + 1).to_string());
    }
    current
}

pub struct Outcome {
    pub host: String,
    pub head: String,
    pub bundled: bool,
    pub exit: i32,
}

pub fn run(home: &Path, cfg: &SiteConfig, req: &Request) -> Result<Outcome, String> {
    let host_name = req
        .host
        .clone()
        .or_else(|| cfg.host_run.host.clone())
        .ok_or("no host: pass --host or set host_run.host in the site config")?;
    let registry_path = expand(home, &cfg.paths.hosts);
    let registry = HostRegistry::load(&registry_path).map_err(|e| format!("host registry: {e}"))?;
    let host = registry
        .resolve(&host_name)
        .ok_or_else(|| format!("host {host_name} is not in the host registry"))?;
    let profile = super::host_profile::load_for_host(home, cfg, &host.id)?;
    // The checkout holds the local checkout's history: the profile's checkout of the repository
    // its origin names, else the registry's one repository.
    let origin = git(&req.checkout, &["remote", "get-url", "origin"])
        .ok()
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned());
    let profiled = profile
        .as_ref()
        .zip(origin.as_deref())
        .and_then(|(p, origin)| p.checkout_for_origin(origin))
        .map(|(_, path)| path.to_owned());
    let root = match profiled {
        Some(path) => path,
        None => host
            .repo(&cfg.host_run.repo)
            .ok_or_else(|| {
                format!(
                    "host {} has no repo {} in the registry",
                    host.id, cfg.host_run.repo
                )
            })?
            .root
            .clone(),
    };
    let prefix = route(host)?;
    let root = home_form(&root);
    let mut effective = cfg.host_run.clone();
    if let Some(profile) = &profile {
        if let Some(bin) = profile.python_bin() {
            effective.path_prepend.insert(0, home_form(&bin));
        }
        // Each role takes the profile's rule over the drives as they measure on that host now.
        let free = |drive: &Drive| remote_free_gb(&prefix, &drive.path);
        for (role, tail) in [(Build, "plangraph/cargo-target"), (Worktree, "plangraph")] {
            if profile.drives_for(role).is_empty() {
                continue;
            }
            let cursor = next_cursor(home, &host.id, role.name());
            let drive = profile.pick(role, cursor, &free).ok_or_else(|| {
                format!(
                    "host profile: no {} drive with room on {}",
                    role.name(),
                    host.id
                )
            })?;
            let dir = format!("{}/{tail}", home_form(drive.path.trim_end_matches('/')));
            match role {
                Build => effective.target_dir = dir,
                _ => effective.work_dir = dir,
            }
        }
    }
    let head = git(&req.checkout, &["rev-parse", "HEAD"])?;
    if !head.status.success() {
        return Err("checkout has no HEAD commit".into());
    }
    let head = String::from_utf8_lossy(&head.stdout).trim().to_owned();
    let on_base = git(
        &req.checkout,
        &["merge-base", "--is-ancestor", "HEAD", &cfg.host_run.base],
    )?
    .status
    .success();
    let name = req
        .run_key
        .clone()
        .unwrap_or_else(|| run_name(&req.checkout));
    let git_ref = format!("refs/host-run/{name}");
    let bundle_path = format!("/tmp/plangraph-host-run-{name}.bundle");
    if !on_base {
        let local = tempfile::Builder::new()
            .suffix(".bundle")
            .tempfile()
            .map_err(|e| e.to_string())?;
        let range = format!("{}..HEAD", cfg.host_run.base);
        let made = git(
            &req.checkout,
            &["bundle", "create", &local.path().to_string_lossy(), &range],
        )?;
        if !made.status.success() {
            return Err(format!("git bundle {range} failed"));
        }
        let bytes = std::fs::read(local.path()).map_err(|e| e.to_string())?;
        let target = format!("of={bundle_path}");
        let code = feed(command(&prefix, &["dd", &target, "status=none"]), &bytes)?;
        if code != 0 {
            return Err(format!("bundle upload to {} failed (exit {code})", host.id));
        }
    }
    let mut text = String::new();
    for key in ["CARGO_BUILD_JOBS", "RUST_TEST_THREADS"] {
        if let Ok(value) = std::env::var(key) {
            text += &format!("export {key}={}\n", sh_quote(&value));
        }
    }
    text += &script(
        &effective,
        &Plan {
            root: &root,
            name: &name,
            git_ref: if on_base { &head } else { &git_ref },
            bundle: (!on_base).then_some(bundle_path.as_str()),
            commands: &req.commands,
            full_output: req.full_output,
            remove_bundle_ref: req.run_key.is_some(),
        },
    )?;
    let exit = feed(command(&prefix, &["bash", "-s"]), text.as_bytes())?;
    Ok(Outcome {
        host: host.id.clone(),
        head,
        bundled: !on_base,
        exit,
    })
}
