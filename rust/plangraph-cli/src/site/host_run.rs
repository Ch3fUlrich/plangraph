//! `plangraph host-run [--host ID] CHECKOUT CMD...`: run shell commands against a local
//! checkout's HEAD on a registry host. A HEAD that is not on the base ref travels as a git
//! bundle of base..HEAD; the host checks it out in a disposable worktree beside its main
//! checkout, runs every command from the worktree root, prints each command's last lines and
//! exit code, removes the worktree and exits nonzero when any command failed. Host route,
//! WSL distribution and checkout root come from the host registry; the rest from the
//! `[host_run]` table of the site config.
use super::config::{expand, SiteConfig};

mod script;
use pg_worker_core::host_profile::{
    home_form, reserve_drive_cursor, Drive,
    DriveRole::{Build, Worktree},
    HostProfile, Selection,
};
use pg_worker_core::hosts::{HostEntry, HostRegistry, Transport};
use pg_worker_core::run::record::new_run_id;
use pg_worker_core::{cargo_cache, cargo_pool, host_command};
pub use script::{script, sh_quote, Plan};
use script::{script_with_work_root, ManagedRoot};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const USAGE: &str =
    "usage: plangraph host-run [--host ID] [--run-key KEY] [--full-output] CHECKOUT CMD [CMD...]";
const CONNECTED: &str = "PLANGRAPH_HOST_RUN_CONNECTED";
const CLIENT_STREAM_FD: i32 = 3;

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

/// A readable worktree label derived from the checkout directory name.
pub fn run_name(checkout: &Path) -> String {
    let base = checkout
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let name: String = base
        .chars()
        .take(80)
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
    command.args(["-c", script]).stdin(Stdio::null());
    cargo_pool::configure_build_command(
        &mut command,
        &primary,
        cargo_pool::host_cores(),
        Some(limit),
        pg_worker_core::rust_build::BuildMode::Suite,
    )
    .map_err(|error| error.to_string())?;
    #[cfg(unix)]
    if std::env::var_os(CONNECTED).is_some() {
        return pg_worker_core::stall::status_with_cancel(&mut command, client_disconnected)
            .map(|status| status.code().unwrap_or(1))
            .map_err(|error| error.to_string());
    }
    let status = pg_worker_core::stall::spawn_retrying(&mut command)
        .and_then(|mut child| child.wait())
        .map_err(|error| error.to_string())?;
    Ok(status.code().unwrap_or(1))
}

/// The framed script exhausts all client input. Readability or a hangup now means the stream ended.
#[cfg(unix)]
fn client_disconnected() -> bool {
    let mut input = libc::pollfd {
        fd: CLIENT_STREAM_FD,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: input points to one initialized pollfd and the zero timeout never blocks.
    (unsafe { libc::poll(&mut input, 1, 0) }) > 0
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

enum InputEnd {
    Eof,
    ClientLifetime,
}

/// Send a bundle to EOF or a framed script whose input stays open while the client lives.
fn feed(mut command: Command, input: &[u8], end: InputEnd) -> Result<i32, String> {
    let mut child = command
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot start the host shell: {e}"))?;
    let mut stdin = child.stdin.take().ok_or("no stdin")?;
    stdin
        .write_all(input)
        .map_err(|e| format!("cannot send to the host: {e}"))?;
    let _connection = match end {
        InputEnd::Eof => {
            drop(stdin);
            None
        }
        InputEnd::ClientLifetime => {
            stdin
                .write_all(&[0])
                .map_err(|e| format!("cannot finish the host script: {e}"))?;
            Some(stdin)
        }
    };
    let status = child.wait().map_err(|e| e.to_string())?;
    Ok(status.code().unwrap_or(1))
}

/// GiB free on `path` of the host, measured there; `None` when the path is absent or unreadable.
fn remote_free_gb(prefix: &[String], path: &str) -> Option<u64> {
    let drive = script::remote_value("drive", &home_form(path)).ok()?;
    let script = format!("df -Pk -- {drive} 2>/dev/null | tail -n 1\n");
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

/// Reserve the next round-robin index for a drive role on this host.
fn next_cursor(home: &Path, host: &str, role: &str) -> Result<u64, String> {
    let dir = crate::paths::state(home).join("host-profile-cursor");
    let file = dir.join(format!("{host}-{role}"));
    reserve_drive_cursor(&file).map_err(|error| format!("{host} {role} drive cursor: {error}"))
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
    let env = profile
        .as_ref()
        .map(|profile| profile.env("$HOME", 0, &|_| None));
    let project = origin
        .as_deref()
        .and_then(HostProfile::repo_of_origin)
        .unwrap_or(&cfg.host_run.repo);
    let managed = env
        .as_ref()
        .and_then(|env| ManagedRoot::from_env(project, env));
    let mut effective = cfg.host_run.clone();
    if let Some(profile) = &profile {
        if let Some(bin) = profile.python_bin() {
            effective.path_prepend.insert(0, home_form(&bin));
        }
        // Each role takes the profile's rule over the drives as they measure on that host now.
        let free = |drive: &Drive| remote_free_gb(&prefix, &drive.path);
        for (role, tail) in [(Build, "plangraph/cargo-target"), (Worktree, "plangraph")] {
            if (role == Worktree && managed.is_some()) || profile.drives_for(role).is_empty() {
                continue;
            }
            let cursor = if profile.rule(role) == Selection::RoundRobin {
                next_cursor(home, &host.id, role.name())?
            } else {
                0
            };
            let drive = profile.pick(role, cursor, &free).ok_or_else(|| {
                format!(
                    "host profile: no {} drive with room on {}",
                    role.name(),
                    host.id
                )
            })?;
            let path = home_form(&drive.path);
            let dir = format!("{}/{tail}", path.trim_end_matches('/'));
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
    let run_id = new_run_id();
    let label = req
        .run_key
        .clone()
        .unwrap_or_else(|| run_name(&req.checkout));
    let name = format!("{label}-{run_id}");
    let git_ref = format!("refs/host-run/{run_id}");
    let bundle_path = format!("/tmp/plangraph-host-run-{run_id}.bundle");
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
        let code = feed(
            command(&prefix, &["dd", &target, "status=none"]),
            &bytes,
            InputEnd::Eof,
        )?;
        if code != 0 {
            return Err(format!("bundle upload to {} failed (exit {code})", host.id));
        }
    }
    // Read commands from a separate descriptor so Bash can leave the client stream alone.
    let mut text = format!(
        "export {CONNECTED}=1; IFS= read -r -d '' body && exec bash /dev/fd/4 4<<<\"$body\"; exit \"$?\"\n"
    );
    for key in ["CARGO_BUILD_JOBS", "RUST_TEST_THREADS"] {
        if let Ok(value) = std::env::var(key) {
            text += &format!("export {key}={}\n", sh_quote(&value));
        }
    }
    text += &script_with_work_root(
        &effective,
        &Plan {
            root: &root,
            name: &name,
            git_ref: if on_base { &head } else { &git_ref },
            bundle: (!on_base).then_some(bundle_path.as_str()),
            commands: &req.commands,
            full_output: req.full_output,
        },
        managed,
    )?;
    if text.contains('\0') {
        return Err("host-run script contains a NUL byte".into());
    }
    let exit = feed(
        command(&prefix, &["bash", "-s"]),
        text.as_bytes(),
        InputEnd::ClientLifetime,
    )?;
    Ok(Outcome {
        host: host.id.clone(),
        head,
        bundled: !on_base,
        exit,
    })
}
