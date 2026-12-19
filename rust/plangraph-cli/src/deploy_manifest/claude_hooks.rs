//! Resolve the command-hook destinations before their settings become active.
use super::{on_roles, Manifest};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};

pub(crate) const SETTINGS_PATH: &str = ".claude/settings.json";

#[derive(Deserialize)]
struct Settings {
    #[serde(default)]
    hooks: BTreeMap<String, Vec<HookGroup>>,
}

#[derive(Deserialize)]
struct HookGroup {
    hooks: Vec<Hook>,
}

#[derive(Deserialize)]
struct Hook {
    #[serde(rename = "type")]
    kind: String,
    command: Option<String>,
}

impl Manifest {
    /// Map each registered command hook path to the Cargo package and binary deployed there.
    pub fn claude_hook_binaries(
        &self,
        settings: &str,
    ) -> Result<BTreeMap<String, (&str, &str)>, String> {
        let settings: Settings =
            serde_json::from_str(settings).map_err(|error| format!("{SETTINGS_PATH}: {error}"))?;
        // Project settings apply even on hosts without a configured role.
        let roles = BTreeSet::new();
        let mut binaries = BTreeMap::new();
        for (event, groups) in settings.hooks {
            for hook in groups.into_iter().flat_map(|group| group.hooks) {
                if hook.kind != "command" {
                    continue;
                }
                let path = hook
                    .command
                    .as_deref()
                    .and_then(executable_path)
                    .ok_or_else(|| {
                        format!(
                            "{SETTINGS_PATH}: {event} command hook needs a literal executable path"
                        )
                    })?;
                let mut entries = self.binary.iter().filter(|entry| {
                    on_roles(&entry.hosts, &roles)
                        && if entry.install_paths.is_empty() {
                            path == format!("~/.local/bin/{}", entry.bin)
                        } else {
                            entry.install_paths_on(&roles).contains(&path.as_str())
                        }
                });
                let entry = entries.next().ok_or_else(|| {
                    format!("{SETTINGS_PATH}: {path} has no installation for all hosts in deploy/manifest.toml")
                })?;
                if entries.next().is_some() {
                    return Err(format!(
                        "{SETTINGS_PATH}: {path} has multiple manifest binaries"
                    ));
                }
                binaries.insert(path, (entry.package.as_str(), entry.bin.as_str()));
            }
        }
        Ok(binaries)
    }
}

/// Read the executable in a direct invocation or in the registered sh positional-argument wrapper.
fn executable_path(command: &str) -> Option<String> {
    let command = command.trim();
    let (word, rest) = if let Some(wrapper) = command.strip_prefix("sh -c '") {
        let (body, argument) = wrapper.rsplit_once("' _ ")?;
        let body = body.strip_prefix(r#"test -x "$1" || exit 1; "#)
            .or_else(|| body.strip_prefix(r#"if ! test -x "$1"; then printf "Missing executable %s. Run tools/hooks/install_hooks.sh --session-rust from the checkout.\n" "$1" >&2; exit 1; fi; "#))
            .unwrap_or(body);
        let exec = body.strip_prefix(r#"exec "$1" "#)?;
        if exec != r#""$@""# && !literal_arguments(exec) {
            return None;
        }
        path_word(argument)?
    } else {
        path_word(command)?
    };
    if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
        return None;
    }
    if !literal_arguments(rest) {
        return None;
    }
    let (root, path) = match word {
        word if word.starts_with("\"") => {
            let word = word.strip_prefix('"')?.strip_suffix('"')?;
            if let Some(path) = word
                .strip_prefix("$HOME/")
                .or_else(|| word.strip_prefix("${HOME}/"))
            {
                ("~/", path)
            } else {
                ("/", word.strip_prefix('/')?)
            }
        }
        word if word.starts_with("~/") => ("~/", word.strip_prefix("~/")?),
        word => ("/", word.strip_prefix('/')?),
    };
    if path
        .split('/')
        .any(|part| part.is_empty() || part == "." || part == "..")
        || path
            .chars()
            .any(|c| c.is_control() || "\\$`'\";&|<>()*?[]{}".contains(c))
    {
        return None;
    }
    Some(format!("{root}{path}"))
}

/// Accept ordinary argument words without any additional shell evaluation.
fn literal_arguments(rest: &str) -> bool {
    rest.bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b" \t-_./=:@+,".contains(&byte))
}

/// Keep double quotes so that a quoted tilde and an expanding HOME stay distinct.
fn path_word(command: &str) -> Option<(&str, &str)> {
    let end = if let Some(quoted) = command.strip_prefix('"') {
        quoted.find('"')? + 2
    } else {
        command.find(char::is_whitespace).unwrap_or(command.len())
    };
    Some(command.split_at(end))
}

#[cfg(test)]
#[test]
fn round_two_wrapped_hook_accepts_executable_arguments() {
    assert_eq!(
        executable_path(r#"sh -c 'exec "$1" "$@"' _ /fixture/hook --mode pre"#).as_deref(),
        Some("/fixture/hook"),
    );
}

/// Manifest validation covers the whole hook invocation.
#[cfg(test)]
#[test]
fn manifested_hook_rejects_nonliteral_shell_arguments() {
    for cmd in [
        "/fixture/hook --mode pre; printf fixture",
        "/fixture/hook | printf fixture",
        "/fixture/hook && printf fixture",
        "/fixture/hook $(printf fixture)",
        r#"sh -c 'printf fixture; exec "$1" "$@"' _ /fixture/hook"#,
    ] {
        assert!(executable_path(cmd).is_none(), "{cmd}");
    }
}
