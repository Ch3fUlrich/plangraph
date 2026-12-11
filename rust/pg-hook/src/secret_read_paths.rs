//! Resolve file operands against the shared credential-path policy.
use serde::Deserialize;
use std::path::{Component, Path, PathBuf};

#[derive(Deserialize)]
struct SecretPaths {
    home_relative: Vec<String>,
    config_home_relative: Vec<String>,
    session_guard_extra_home_relative: Vec<String>,
}

/// Resolve home and absolute config-home entries from the versioned path policy.
fn session_guard_paths(home: &Path, xdg_config_home: Option<&Path>) -> Vec<PathBuf> {
    let policy: SecretPaths = serde_json::from_str(include_str!(
        "../../../src/plangraph/config/secret_paths.json"
    ))
    .expect("valid credential path policy");
    let default = home.join(".config");
    let mut paths = policy
        .home_relative
        .iter()
        .chain(&policy.session_guard_extra_home_relative)
        .map(|path| home.join(path))
        .collect::<Vec<_>>();
    for root in std::iter::once(default.as_path())
        .chain(xdg_config_home.filter(|path| path.is_absolute() && *path != default))
    {
        paths.extend(
            policy
                .config_home_relative
                .iter()
                .map(|path| root.join(path)),
        );
    }
    paths
}

const MAX_WALK: usize = 4096;

/// The host facts a path check needs.
pub struct Context {
    home: PathBuf,
    xdg: PathBuf,
    cwd: PathBuf,
    pub(super) deny: Vec<PathBuf>,
}

impl Context {
    pub(super) fn new(home: &Path, xdg_config_home: Option<&Path>, cwd: &Path) -> Self {
        let mut deny = session_guard_paths(home, xdg_config_home);
        // A symlinked home must not hide a denied path: add the resolved spelling too.
        let resolved: Vec<PathBuf> = deny
            .iter()
            .filter_map(|path| std::fs::canonicalize(path).ok())
            .collect();
        deny.extend(resolved);
        Context {
            home: home.to_path_buf(),
            xdg: xdg_config_home
                .map(Path::to_path_buf)
                .unwrap_or_else(|| home.join(".config")),
            cwd: cwd.to_path_buf(),
            deny,
        }
    }

    fn expand(&self, word: &str) -> String {
        let home = self.home.to_string_lossy();
        let xdg = self.xdg.to_string_lossy();
        let mut text = word.to_owned();
        if text == "~" || text.starts_with("~/") {
            text = format!("{home}{}", &text[1..]);
        }
        for (name, value) in [("HOME", &home), ("XDG_CONFIG_HOME", &xdg)] {
            text = text
                .replace(&format!("${{{name}}}"), value)
                .replace(&format!("${name}"), value);
        }
        text
    }

    /// Match a pathname as written or through a symlink to a protected location.
    fn denied(&self, path: &Path) -> bool {
        let resolved = std::fs::canonicalize(path).ok();
        self.deny.iter().any(|denied| {
            path.starts_with(denied)
                || resolved
                    .as_ref()
                    .is_some_and(|real| real.starts_with(denied))
        })
    }

    /// The first existing or literal path a word names that lies under the credential list.
    pub(super) fn secret_in(&self, word: &str) -> Option<PathBuf> {
        let word = word
            .split_once('=')
            .filter(|_| word.starts_with('-'))
            .map_or(word, |(_, v)| v);
        let text = self.expand(word);
        if text.is_empty() || text.starts_with('-') {
            return None;
        }
        let path = normalize(&self.cwd.join(&text));
        if has_glob(&text) {
            let hits = expand_glob(&path);
            if let Some(hit) = hits.iter().find(|hit| self.denied(hit)) {
                return Some(hit.clone());
            }
            // An empty expansion under a denied directory still names that directory.
            let literal: PathBuf = path
                .components()
                .take_while(|c| !has_glob(&c.as_os_str().to_string_lossy()))
                .collect();
            return self.denied(&literal).then_some(literal);
        }
        self.denied(&path).then_some(path)
    }
}

fn has_glob(text: &str) -> bool {
    text.contains(['*', '?', '['])
}

/// Remove `.` and resolve `..` lexically.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Expand a glob against the file system, one component at a time, within a visit budget.
fn expand_glob(pattern: &Path) -> Vec<PathBuf> {
    let mut paths = vec![PathBuf::new()];
    let mut budget = MAX_WALK;
    for component in pattern.components() {
        let name = component.as_os_str().to_string_lossy().into_owned();
        let mut next = Vec::new();
        for base in &paths {
            if !has_glob(&name) {
                next.push(base.join(&name));
                continue;
            }
            let Ok(matcher) = globset::Glob::new(&name).map(|glob| glob.compile_matcher()) else {
                continue;
            };
            let Ok(entries) = std::fs::read_dir(base) else {
                continue;
            };
            for entry in entries.flatten() {
                budget = budget.saturating_sub(1);
                if budget == 0 {
                    return next;
                }
                let entry_name = entry.file_name();
                if matcher.is_match(Path::new(&entry_name)) {
                    next.push(base.join(entry_name));
                }
            }
        }
        paths = next;
    }
    paths.retain(|path| path.exists());
    paths
}
