use regex::Regex;
use std::sync::LazyLock;

static PROMPT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[\s=;|&(]|\\)read-host(?:[\s;|&)]|$)")
        .expect("valid PowerShell command pattern")
});
static SHELL_READ: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|[;|&(]\s*|\b(?:if|then|elif|else|do|while|until)\s+)read(?:[\s;|&)]|$)")
        .expect("valid shell command pattern")
});
static PLACEHOLDER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"<[\p{L}_][\p{L}\p{N}_ ./:-]*>").expect("valid placeholder pattern")
});

/// Check shell fences in a writer report before treating it as a batch handoff.
pub(super) fn lint(text: &str) -> Result<(), String> {
    let mut fence: Option<(u8, usize, bool)> = None;
    for (index, raw) in text.lines().enumerate() {
        let line = raw.trim_start_matches(' ');
        let marker = line.as_bytes().first().copied().unwrap_or_default();
        let width = line.bytes().take_while(|&byte| byte == marker).count();
        let marker_line = matches!(marker, b'`' | b'~') && raw.len() - line.len() < 4;
        if let Some((open, minimum, commands)) = fence {
            if marker_line && marker == open && width >= minimum && line[width..].trim().is_empty()
            {
                fence = None;
            } else if let Some(reason) = commands.then(|| command_problem(line.trim())).flatten() {
                return Err(format!("writer status line {}: {reason}", index + 1));
            }
        } else if marker_line && width >= 3 {
            let language = line[width..].split_whitespace().next().unwrap_or("");
            let commands = matches!(
                language.to_ascii_lowercase().as_str(),
                "" | "bash"
                    | "sh"
                    | "zsh"
                    | "fish"
                    | "shell"
                    | "shell-session"
                    | "console"
                    | "powershell"
                    | "ps1"
                    | "pwsh"
                    | "cmd"
                    | "bat"
            );
            fence = Some((marker, width, commands));
        }
    }
    Ok(())
}

/// Name the first interactive input or placeholder found on one command line.
fn command_problem(line: &str) -> Option<&'static str> {
    let line = line.strip_prefix("$ ").unwrap_or(line);
    if line.starts_with('#') {
        None
    } else if PROMPT.is_match(line) {
        Some("interactive Read-Host command requires unattended arguments")
    } else if SHELL_READ.is_match(line) {
        Some("interactive read command requires unattended arguments")
    } else if PLACEHOLDER.is_match(line) {
        Some("command contains an angle-bracket placeholder")
    } else {
        None
    }
}
