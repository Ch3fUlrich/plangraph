//! `plangraph keeper --as ROLE ARGS...`: the keeper client as one principal. URL, token file
//! and timeout come from `[keeper]` and `[keeper.profiles.ROLE]` of the site config, so a
//! role is a config profile instead of a wrapper script per role. The Python keeper CLI of
//! the configured checkout runs in that checkout; a relative `--file` argument is resolved
//! from the caller's directory first. Exit code is the client's, 124 on timeout.
use super::config::{expand, SiteConfig};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

pub const TIMEOUT_EXIT: i32 = 124;

#[derive(Debug, PartialEq)]
pub struct Invocation {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: Vec<(String, String)>,
    pub timeout: Duration,
}

/// `--file X` and `--file=X` with a relative X become absolute from `cwd`.
pub fn absolute_file_args(args: &[String], cwd: &Path) -> Vec<String> {
    let abs = |v: &str| {
        let p = Path::new(v);
        if p.is_absolute() || v == "-" {
            v.to_owned()
        } else {
            cwd.join(p).to_string_lossy().into_owned()
        }
    };
    let mut out = Vec::with_capacity(args.len());
    let mut next_is_file = false;
    for arg in args {
        if next_is_file {
            out.push(abs(arg));
            next_is_file = false;
        } else if arg == "--file" {
            out.push(arg.clone());
            next_is_file = true;
        } else if let Some(v) = arg.strip_prefix("--file=") {
            out.push(format!("--file={}", abs(v)));
        } else {
            out.push(arg.clone());
        }
    }
    out
}

/// Refuse a token file another account can read; its content is never opened here.
fn private_file(path: &Path) -> Result<(), String> {
    let meta = std::fs::metadata(path).map_err(|_| "token file missing".to_string())?;
    if !meta.is_file() {
        return Err("token file is not a regular file".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o077 != 0 {
            return Err("token file is readable by other accounts (want mode 0600)".into());
        }
    }
    Ok(())
}

pub fn plan(
    home: &Path,
    cfg: &SiteConfig,
    role: &str,
    args: &[String],
    cwd: &Path,
) -> Result<Invocation, String> {
    let profile =
        cfg.keeper.profiles.get(role).ok_or_else(|| {
            format!("site config has no keeper.profiles.{role} (needs token_file)")
        })?;
    let url = profile
        .url
        .clone()
        .or_else(|| cfg.keeper.url.clone())
        .ok_or("site config has no keeper.url")?;
    let token = expand(home, &profile.token_file);
    private_file(&token).map_err(|e| format!("keeper.profiles.{role}.token_file: {e}"))?;
    let checkout = expand(home, &cfg.paths.checkout);
    let src = checkout.join("src");
    if !src.join("plangraph/keeper/cli.py").is_file() {
        return Err("paths.checkout has no src/plangraph/keeper/cli.py".into());
    }
    let mut full = vec!["-m".to_owned(), "plangraph.keeper.cli".to_owned()];
    full.extend(absolute_file_args(args, cwd));
    Ok(Invocation {
        program: cfg.keeper.python.clone(),
        args: full,
        cwd: checkout,
        env: vec![
            ("PG_URL".into(), url),
            ("PG_TOKEN_FILE".into(), token.to_string_lossy().into_owned()),
            ("PYTHONPATH".into(), src.to_string_lossy().into_owned()),
        ],
        timeout: Duration::from_secs(profile.timeout_s.unwrap_or(cfg.keeper.timeout_s)),
    })
}

/// Run with inherited stdio; kill at the timeout.
pub fn execute(inv: &Invocation) -> Result<i32, String> {
    let mut child = Command::new(&inv.program)
        .args(&inv.args)
        .current_dir(&inv.cwd)
        .envs(inv.env.iter().map(|(k, v)| (k, v)))
        .spawn()
        .map_err(|e| format!("cannot start the keeper client: {e}"))?;
    let deadline = Instant::now() + inv.timeout;
    loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            return Ok(status.code().unwrap_or(1));
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            eprintln!("keeper: client exceeded {} s", inv.timeout.as_secs());
            return Ok(TIMEOUT_EXIT);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}
