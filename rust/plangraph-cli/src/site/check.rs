//! `plangraph doctor site`: list executables in the site directories that were not installed
//! from the repository and fail when there is one. Installed means named in a release receipt
//! (`host-sync --install-release`) with the receipted digest, or a symlink into the product
//! checkout. Third-party tools pass by file name (`site_check.allow`). Directories holding a
//! `.git` entry are checkout copies and are skipped. Scripts count whether or not their
//! executable bit is set.
use super::config::{expand, SiteConfig};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

const SCRIPT_SUFFIXES: [&str; 4] = [".sh", ".py", ".ps1", ".bash"];
const RECEIPTS: [&str; 2] = ["release-built-tree.json", "release-keeper-built-tree.json"];
const SKIP_DIRS: [&str; 5] = [".git", "target", "node_modules", "__pycache__", ".venv"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    /// A text file with a shebang or a script suffix.
    Script,
    /// A non-script executable.
    Binary,
    /// A symlink that leaves the product checkout.
    Link,
    /// A `.bak`/`.pre-`/`~` copy.
    Backup,
    /// Named in a release receipt but its bytes differ from the receipted digest.
    Modified,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Script => "script",
            Kind::Binary => "binary",
            Kind::Link => "link",
            Kind::Backup => "backup",
            Kind::Modified => "modified",
        }
    }
}

#[derive(Debug, PartialEq)]
pub struct Finding {
    /// Path shown with the home directory as `~`.
    pub shown: String,
    pub kind: Kind,
}

#[derive(Debug, Default)]
pub struct Report {
    pub findings: Vec<Finding>,
    pub installed: usize,
    pub allowed: usize,
    pub dirs: usize,
    pub missing_dirs: usize,
}

/// File name -> sha256 of every binary a release receipt in `state` lists (schema 1 or 2).
pub fn receipted(state: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for name in RECEIPTS {
        let Ok(text) = fs::read_to_string(state.join(name)) else {
            continue;
        };
        let Ok(doc) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        if !doc
            .get("schema")
            .and_then(|s| s.as_u64())
            .is_none_or(|s| s == 1 || s == 2)
        {
            continue;
        }
        if let Some(bins) = doc.get("binaries").and_then(|b| b.as_object()) {
            for (bin, rec) in bins {
                let sha = rec
                    .as_str()
                    .or_else(|| rec.get("sha256").and_then(|s| s.as_str()));
                if let Some(sha) = sha.filter(|s| !s.is_empty()) {
                    out.insert(bin.clone(), sha.to_owned());
                }
            }
        }
    }
    out
}

fn is_backup(name: &str) -> bool {
    name.contains(".bak")
        || name.contains(".pre-")
        || name.ends_with('~')
        || name.ends_with(".orig")
}

fn executable(meta: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        false
    }
}

fn starts_with_shebang(path: &Path) -> bool {
    use std::io::Read;
    let mut head = [0u8; 2];
    fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut head))
        .is_ok()
        && &head == b"#!"
}

struct Ctx<'a> {
    home: &'a Path,
    checkout: Option<PathBuf>,
    receipts: BTreeMap<String, String>,
    allow: &'a [String],
}

impl Ctx<'_> {
    fn shown(&self, path: &Path) -> String {
        match path.strip_prefix(self.home) {
            Ok(rest) => format!("~/{}", rest.display()),
            Err(_) => path.display().to_string(),
        }
    }

    /// None when the entry is not an executable or script at all.
    fn classify(&self, path: &Path, name: &str, report: &mut Report) -> Option<Kind> {
        let link = fs::symlink_metadata(path).ok()?.file_type().is_symlink();
        let meta = fs::metadata(path).ok();
        let is_file = meta.as_ref().is_some_and(|m| m.is_file());
        let script_name = SCRIPT_SUFFIXES.iter().any(|s| name.ends_with(s));
        let exec = meta.as_ref().is_some_and(executable);
        // A shebang file counts without its executable bit: `sh FILE` still runs it.
        let shebang = is_file && !exec && !script_name && starts_with_shebang(path);
        if !(link || (is_file && (exec || script_name || shebang))) {
            return None;
        }
        if self.allow.iter().any(|a| a == name) {
            report.allowed += 1;
            return None;
        }
        if is_backup(name) {
            return Some(Kind::Backup);
        }
        if link {
            let target = fs::canonicalize(path).ok();
            let inside = match (&target, &self.checkout) {
                (Some(t), Some(c)) => t.starts_with(c),
                _ => false,
            };
            if inside {
                report.installed += 1;
                return None;
            }
            return Some(Kind::Link);
        }
        if let Some(sha) = self.receipts.get(name) {
            let actual = crate::deploy_manifest::stamp::sha256_file(path).ok();
            if actual.as_deref() == Some(sha.as_str()) {
                report.installed += 1;
                return None;
            }
            return Some(Kind::Modified);
        }
        if script_name || starts_with_shebang(path) {
            Some(Kind::Script)
        } else {
            Some(Kind::Binary)
        }
    }

    fn walk(&self, dir: &Path, depth: usize, report: &mut Report) {
        if dir.join(".git").exists() {
            return;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        let mut entries: Vec<_> = entries.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            let real_dir = entry.file_type().is_ok_and(|t| t.is_dir());
            if real_dir {
                if depth > 1 && !SKIP_DIRS.contains(&name.as_str()) {
                    self.walk(&path, depth - 1, report);
                }
                continue;
            }
            if let Some(kind) = self.classify(&path, &name, report) {
                report.findings.push(Finding {
                    shown: self.shown(&path),
                    kind,
                });
            }
        }
    }
}

pub fn scan(home: &Path, cfg: &SiteConfig, state: &Path) -> Report {
    let ctx = Ctx {
        home,
        checkout: fs::canonicalize(expand(home, &cfg.paths.checkout)).ok(),
        receipts: receipted(state),
        allow: &cfg.site_check.allow,
    };
    let mut report = Report::default();
    for dir in &cfg.site_check.dirs {
        let path = expand(home, &dir.path);
        if !path.is_dir() {
            report.missing_dirs += 1;
            continue;
        }
        report.dirs += 1;
        ctx.walk(&path, dir.depth.max(1), &mut report);
    }
    report
}

/// The summary line for this host's own site config, or why it could not be read.
pub fn host_sync_line(home: &Path) -> String {
    match SiteConfig::load(home) {
        Ok(cfg) => summary(&scan(
            home,
            &cfg,
            &crate::host_sync::release::state_path(home),
        )),
        Err(e) => format!("site-check: skipped ({e})"),
    }
}

/// `site-check: unmanaged=N (script=a link=b ...) installed=M allowed=K dirs=D`.
pub fn summary(report: &Report) -> String {
    let mut by_kind: BTreeMap<Kind, usize> = BTreeMap::new();
    for f in &report.findings {
        *by_kind.entry(f.kind).or_default() += 1;
    }
    let kinds: Vec<String> = by_kind
        .iter()
        .map(|(k, n)| format!("{}={n}", k.label()))
        .collect();
    format!(
        "site-check: unmanaged={}{} installed={} allowed={} dirs={} missing_dirs={}",
        report.findings.len(),
        if kinds.is_empty() {
            String::new()
        } else {
            format!(" ({})", kinds.join(" "))
        },
        report.installed,
        report.allowed,
        report.dirs,
        report.missing_dirs
    )
}

/// Where this host's Rust build settings differ from the repository's: the host file that
/// `plangraph setup apply` writes is missing a key, or the environment turns incremental off
/// outside CI. Empty when the host builds as configured.
pub fn rust_build_drift(home: &Path) -> Vec<String> {
    let (code, rows) = crate::setup::run_selected(
        home,
        crate::setup::MANIFEST,
        crate::setup::Mode::Check,
        Some("rust-build"),
    );
    let mut drift: Vec<String> = if code == 0 { Vec::new() } else { rows };
    let wanted = pg_worker_core::rust_build::RustBuild::current();
    let ci = std::env::var("CI").is_ok_and(|v| v == "true" || v == "1");
    if wanted.incremental && !ci && std::env::var("CARGO_INCREMENTAL").is_ok_and(|v| v == "0") {
        drift.push("the environment turns incremental builds off outside CI".into());
    }
    drift
}
