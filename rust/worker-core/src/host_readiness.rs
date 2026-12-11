//! Token-free readiness; scratch Git metadata never points at the real checkout.
use crate::host_command;
use std::{
    fs, io,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

pub const WRITER_SANDBOX: &str = "workspace-write";
pub(crate) const MAX_AGE_SECS: u64 = 120;
pub const SANDBOX_UNAVAILABLE: &str = "sandbox_unavailable:";

/// A missing user config uses the unattended default. Invalid or interactive
/// settings are refused before the writer contacts a model.
pub fn unattended_codex_approval(codex_home: &Path) -> bool {
    match fs::read_to_string(codex_home.join("config.toml")) {
        Ok(text) => text.parse::<toml::Table>().is_ok_and(|config| {
            config
                .get("approval_policy")
                .is_none_or(|policy| policy.as_str() == Some("never"))
        }),
        Err(error) => error.kind() == io::ErrorKind::NotFound,
    }
}

pub fn sandbox_unavailable(error: &str) -> String {
    let scrubber = crate::run::scrub::Scrubber::from_env(&std::env::vars_os().collect::<Vec<_>>());
    let error = scrubber.scrub(error);
    format!("{SANDBOX_UNAVAILABLE} {error}; operator action: review the bwrap AppArmor profile or user namespace sysctl")
}

/// Identify a sandbox startup error without forwarding unrelated tool output.
pub fn bwrap_start_failure(output: &str) -> Option<&str> {
    output.lines().map(str::trim).find(|line| {
        line.starts_with("bwrap:")
            && ["setting up uid map", "new namespace", "Failed RTM_NEWADDR"]
                .iter()
                .any(|detail| line.contains(detail))
    })
}

#[derive(Clone, Debug, Default, serde::Deserialize, serde::Serialize)]
pub struct SandboxStatus {
    #[serde(default)]
    pub sandbox_ok: bool,
    pub sandbox_error: Option<String>,
}

impl SandboxStatus {
    pub fn from_probe(result: io::Result<()>) -> Self {
        Self {
            sandbox_ok: result.is_ok(),
            sandbox_error: result.err().map(|e| sandbox_unavailable(&e.to_string())),
        }
    }

    pub fn refusal(&self) -> Option<String> {
        (!self.sandbox_ok).then(|| {
            self.sandbox_error.clone().unwrap_or_else(|| {
                sandbox_unavailable("workspace-write sandbox has no successful probe")
            })
        })
    }
}

pub fn valid_sandbox(sandbox: &str) -> bool {
    matches!(sandbox, WRITER_SANDBOX | "read-only" | "danger-full-access")
}

/// Common and per-worktree Git directories that need write access for commits.
pub fn writer_git_dirs(cwd: &Path, path: Option<&str>) -> io::Result<Vec<PathBuf>> {
    let mut command = Command::new("git");
    if let Some(path) = path {
        command.env("PATH", path);
    }
    let out = host_command::output(
        command.current_dir(cwd).args([
            "rev-parse",
            "--path-format=absolute",
            "--git-common-dir",
            "--absolute-git-dir",
        ]),
        Duration::from_secs(15),
    )
    .map_err(|e| io::Error::other(format!("git directory lookup failed: {e}")))?;
    let text = std::str::from_utf8(&out).map_err(io::Error::other)?;
    let dirs: Vec<_> = text.lines().map(PathBuf::from).collect();
    if dirs.len() != 2 || dirs.iter().any(|p| !p.is_absolute()) {
        return Err(io::Error::other(
            "git directory lookup did not return two absolute paths",
        ));
    }
    Ok(dirs)
}

/// The workspace-write overrides used by the native writer and its readiness probe.
pub fn writer_sandbox_args(roots: &[PathBuf]) -> io::Result<Vec<String>> {
    let list = roots
        .iter()
        .map(|root| {
            let text = root
                .to_str()
                .ok_or_else(|| io::Error::other("writable root is not UTF-8"))?;
            serde_json::to_string(text).map_err(io::Error::other)
        })
        .collect::<io::Result<Vec<_>>>()?
        .join(",");
    Ok([
        format!("sandbox_mode=\"{WRITER_SANDBOX}\""),
        "sandbox_workspace_write.network_access=true".to_owned(),
        format!("sandbox_workspace_write.writable_roots=[{list}]"),
    ]
    .into_iter()
    .flat_map(|value| ["-c".to_owned(), value])
    .collect())
}

fn record_path(state: &Path, host: &str, sandbox: &str) -> io::Result<PathBuf> {
    if !crate::fleet_series::valid_host(host) || !valid_sandbox(sandbox) {
        return Err(io::Error::other("invalid readiness host or sandbox"));
    }
    Ok(state
        .join("package-readiness")
        .join(host)
        .join(format!("{sandbox}.json")))
}

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
pub struct Record {
    pub host: String,
    pub sandbox: String,
    pub checked_at: u64,
    pub errors: Vec<String>,
    #[serde(flatten)]
    pub sandbox_status: SandboxStatus,
}

impl Record {
    pub fn read(state: &Path, host: &str, sandbox: &str) -> io::Result<Self> {
        Ok(serde_json::from_slice(&fs::read(record_path(
            state, host, sandbox,
        )?)?)?)
    }

    pub fn save(&self, state: &Path) -> io::Result<()> {
        crate::run::record_io::atomic_write_private(
            &record_path(state, &self.host, &self.sandbox)?,
            &serde_json::to_vec(self)?,
        )
    }

    pub fn refusal(&self, host: &str, sandbox: &str, now: u64) -> Option<String> {
        let reason = if self.host != host {
            "readiness host mismatch"
        } else if self.sandbox != sandbox {
            "readiness sandbox mismatch"
        } else if self.checked_at > now {
            "future readiness"
        } else if now - self.checked_at > MAX_AGE_SECS {
            "stale readiness"
        } else if let Some(reason) = self.sandbox_status.refusal() {
            return Some(reason);
        } else if !self.errors.is_empty() {
            "readiness check failed"
        } else {
            return None;
        };
        Some(reason.into())
    }
}

pub struct Config {
    pub sandbox: String,
    pub project_trusted: bool,
    pub hooks_trusted: bool,
    pub update_prompt_disabled: bool,
    pub mem_available_mb: Option<u64>,
    pub min_mem_mb: u64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Probe {
    Version,
    Login,
    Sandbox,
    Commit,
}
pub trait Runner {
    fn probe(&mut self, probe: Probe, scratch: &Path, sandbox: &str) -> io::Result<()>;
}

#[derive(Default, serde::Serialize)]
pub struct Report {
    pub errors: Vec<String>,
    pub cargo_build: Option<crate::cargo_build_target::Placement>,
    #[serde(flatten)]
    pub sandbox_status: SandboxStatus,
}

pub fn check(config: &Config, scratch: &Path, runner: &mut impl Runner) -> Report {
    let mut errors = Vec::new();
    for (probe, reason) in [
        (Probe::Version, "codex version unavailable"),
        (Probe::Login, "codex login unavailable"),
    ] {
        if runner.probe(probe, scratch, &config.sandbox).is_err() {
            errors.push(reason.into());
        }
    }
    let sandbox_status =
        SandboxStatus::from_probe(runner.probe(Probe::Sandbox, scratch, &config.sandbox));
    if sandbox_status.sandbox_ok
        && runner
            .probe(Probe::Commit, scratch, &config.sandbox)
            .is_err()
    {
        errors.push("scratch worktree commit failed".into());
    }
    for (ok, reason) in [
        (config.project_trusted, "folder trust missing"),
        (
            config.hooks_trusted,
            "hook trust unverified: review configured hooks",
        ),
        (
            config.update_prompt_disabled,
            "startup update prompt not disabled",
        ),
        (
            config
                .mem_available_mb
                .is_some_and(|m| m >= config.min_mem_mb),
            "free memory below floor or unavailable",
        ),
    ] {
        if !ok {
            errors.push(reason.into());
        }
    }
    Report {
        errors,
        sandbox_status,
        cargo_build: None,
    }
}

/// Every hook of the user's hooks.json has the trust record Codex writes when the user accepts it.
/// Codex compares the recorded hash itself and skips a hook that changed since, so a record is enough.
fn user_hooks_trusted(codex_home: &Path, config: &toml::Value) -> bool {
    let state = match config.get("hooks") {
        None => None,
        Some(toml::Value::Table(hooks)) if hooks.keys().all(|key| key == "state") => {
            hooks.get("state")
        }
        Some(_) => return false,
    };
    let file = codex_home.join("hooks.json");
    let text = match fs::read_to_string(&file) {
        Ok(text) => text,
        Err(e) => return e.kind() == io::ErrorKind::NotFound,
    };
    let hooks: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
    let Some(events) = hooks["hooks"].as_object() else {
        return false;
    };
    events.iter().all(|(event, groups)| {
        let mut name = String::new();
        for c in event.chars() {
            if c.is_ascii_uppercase() && !name.is_empty() {
                name.push('_');
            }
            name.push(c.to_ascii_lowercase());
        }
        groups.as_array().is_some_and(|groups| {
            groups.iter().enumerate().all(|(g, group)| {
                let count = group["hooks"].as_array().map_or(0, Vec::len);
                count > 0
                    && (0..count).all(|h| {
                        let key = format!("{}:{name}:{g}:{h}", file.display());
                        state
                            .and_then(|state| state.get(&key)?.get("trusted_hash")?.as_str())
                            .is_some_and(|hash| !hash.is_empty())
                    })
            })
        })
    })
}

pub fn settings(codex_home: &Path, project: &Path, sandbox: String) -> io::Result<Config> {
    let text = fs::read_to_string(codex_home.join("config.toml"))?;
    let config: toml::Value = text.parse().map_err(io::Error::other)?;
    let project = project.canonicalize()?;
    let trusted = config
        .get("projects")
        .and_then(toml::Value::as_table)
        .is_some_and(|projects| {
            projects.iter().any(|(path, value)| {
                Path::new(path).canonicalize().is_ok_and(|p| p == project)
                    && value.get("trust_level").and_then(toml::Value::as_str) == Some("trusted")
            })
        });
    let local_path = project.join(".codex/config.toml");
    let local = match fs::read_to_string(&local_path) {
        Ok(text) => Some(text.parse::<toml::Value>().map_err(io::Error::other)?),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let hooks_trusted = user_hooks_trusted(codex_home, &config)
        && local.as_ref().is_none_or(|c| c.get("hooks").is_none())
        && !project.join(".codex/hooks.json").exists()
        && config.get("plugins").is_none();
    Ok(Config {
        sandbox,
        project_trusted: trusted,
        hooks_trusted,
        update_prompt_disabled: config
            .get("check_for_update_on_startup")
            .and_then(toml::Value::as_bool)
            == Some(false),
        mem_available_mb: crate::host_probe::probe("readiness")
            .ok()
            .map(|p| p.mem_available_mb),
        min_mem_mb: 3000,
    })
}

pub struct Native {
    pub codex: PathBuf,
    pub executable: PathBuf,
    pub tool_path: Option<String>,
}
fn git(dir: &Path, args: &[&std::ffi::OsStr]) -> io::Result<()> {
    host_command::output(
        Command::new("git")
            .current_dir(dir)
            .args([
                "-c",
                "user.name=Readiness",
                "-c",
                "user.email=readiness@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args),
        Duration::from_secs(15),
    )
    .map(|_| ())
}
pub fn commit_child(worktree: &Path) -> io::Result<()> {
    fs::write(worktree.join("ready.txt"), "ready\n")?;
    git(worktree, &["add".as_ref(), "ready.txt".as_ref()])?;
    git(
        worktree,
        &[
            "commit".as_ref(),
            "-qm".as_ref(),
            "readiness probe".as_ref(),
        ],
    )
}
fn configure_sandbox(
    command: &mut Command,
    cwd: &Path,
    sandbox: &str,
    roots: &[PathBuf],
) -> io::Result<()> {
    command.current_dir(cwd).arg("sandbox");
    if sandbox == WRITER_SANDBOX {
        command.args(writer_sandbox_args(roots)?);
    } else {
        command.args(["-c", &format!("sandbox_mode=\"{sandbox}\"")]);
    }
    Ok(())
}

impl Runner for Native {
    fn probe(&mut self, probe: Probe, scratch: &Path, sandbox: &str) -> io::Result<()> {
        let mut cmd = Command::new(&self.codex);
        if let Some(path) = &self.tool_path {
            cmd.env("PATH", path);
        }
        match probe {
            Probe::Version => {
                cmd.arg("--version");
            }
            Probe::Login => {
                cmd.args(["login", "status"]);
            }
            Probe::Sandbox => {
                configure_sandbox(&mut cmd, scratch, sandbox, &[])?;
                let out = host_command::capture(
                    cmd.arg("--").arg(&self.executable).arg("--child-start"),
                    Duration::from_secs(30),
                )?;
                if out.status.success() {
                    return Ok(());
                }
                let stderr = String::from_utf8_lossy(&out.stderr);
                let stdout = String::from_utf8_lossy(&out.stdout);
                return Err(io::Error::other(
                    bwrap_start_failure(&stderr)
                        .or_else(|| bwrap_start_failure(&stdout))
                        .map(str::to_owned)
                        .unwrap_or_else(|| {
                            format!("Codex sandbox startup failed ({})", out.status)
                        }),
                ));
            }
            Probe::Commit => {
                let repo = scratch.join("repository");
                let worktree = scratch.join("worktree");
                if !repo.exists() {
                    fs::create_dir(&repo)?;
                    git(
                        &repo,
                        &["init".as_ref(), "-q".as_ref(), "--template=".as_ref()],
                    )?;
                    git(
                        &repo,
                        &[
                            "commit".as_ref(),
                            "--allow-empty".as_ref(),
                            "-qm".as_ref(),
                            "initial".as_ref(),
                        ],
                    )?;
                    git(
                        &repo,
                        &[
                            "worktree".as_ref(),
                            "add".as_ref(),
                            "--detach".as_ref(),
                            worktree.as_os_str(),
                        ],
                    )?;
                }
                let roots = if sandbox == WRITER_SANDBOX {
                    writer_git_dirs(&worktree, None)?
                } else {
                    Vec::new()
                };
                configure_sandbox(&mut cmd, &worktree, sandbox, &roots)?;
                cmd.arg("--").arg(&self.executable).arg("--child-commit");
            }
        }
        host_command::output(&mut cmd, Duration::from_secs(30)).map(|_| ())
    }
}

pub(crate) struct BuildMountProbe;

impl crate::cargo_build_target::MountProbe for BuildMountProbe {
    #[cfg(target_os = "linux")]
    fn mount_points(&self) -> io::Result<Vec<PathBuf>> {
        crate::reap_journal::mount_points()
    }
    #[cfg(not(target_os = "linux"))]
    fn mount_points(&self) -> io::Result<Vec<PathBuf>> {
        Err(io::Error::other(crate::cargo_build_target::UNAVAILABLE))
    }
    #[cfg(unix)]
    fn identity(&self, path: &Path) -> io::Result<(u64, u64)> {
        use std::os::unix::fs::MetadataExt;
        let meta = fs::symlink_metadata(path)?;
        Ok((meta.dev(), meta.ino()))
    }
    #[cfg(not(unix))]
    fn identity(&self, _: &Path) -> io::Result<(u64, u64)> {
        Err(io::Error::other(crate::cargo_build_target::UNAVAILABLE))
    }
    #[cfg(target_os = "linux")]
    fn writable(&self, path: &Path, directory: bool) -> bool {
        use std::os::unix::ffi::OsStrExt;
        let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
            return false;
        };
        let mode = libc::W_OK | if directory { libc::X_OK } else { 0 };
        let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
        // SAFETY: path is NUL-terminated, and stat is initialized by a successful statvfs.
        unsafe {
            libc::faccessat(libc::AT_FDCWD, path.as_ptr(), mode, libc::AT_EACCESS) == 0
                && libc::statvfs(path.as_ptr(), stat.as_mut_ptr()) == 0
                && stat.assume_init().f_flag & libc::ST_RDONLY == 0
        }
    }
    #[cfg(not(target_os = "linux"))]
    fn writable(&self, _: &Path, _: bool) -> bool {
        false
    }
}
