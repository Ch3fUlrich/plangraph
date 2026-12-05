//! Detectors of the public scan (`tools/split/scrub_check.py` and the credential shape of
//! `src/plangraph/keeper/credential_guard.py`), written so the scrubber replaces exactly what the
//! scan would report. The Python scan stays the authority in CI and pre-push; these patterns
//! track it, and `decisions check` plus the CI scan over `decisions/` catch any drift.
use regex::Regex;
use std::net::Ipv6Addr;
use std::sync::OnceLock;

fn re(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).expect("detector pattern compiles"))
}

/// Home directories (under `/home`, `/var/home`, `/Users` and a drive's `Users`) and their slug forms in
/// tool directory names (`C--Users-<n>-`, `-home-<n>-`). Group 1..4 is the user name.
pub(super) fn home() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(
        &R,
        r#"(?:/var/home|/home|/Users)/([A-Za-z0-9._-]+)|[A-Za-z]:[\\/]Users[\\/]([^\\/\s"']+)|[A-Za-z]--Users-([A-Za-z0-9._]+)|-home-([a-z0-9._]+)"#,
    )
}

/// Generic example names the scan accepts as a home directory.
pub(super) const ALLOW_HOME_NAMES: [&str; 11] = [
    "user", "you", "name", "username", "me", "runner", "example", "alice", "bob", "foo", "x",
];

/// Host names on private-network suffixes; bounded by [`host_bounds`].
pub(super) fn host_suffix() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(
        &R,
        r"(?i)[a-z0-9][a-z0-9-]*(?:\.[a-z0-9-]+)*\.(?:internal|lan|corp|intranet|home\.arpa|ts\.net|tailnet|localdomain)",
    )
}

/// The scan's look-around for host names: no `[\w.-]` before, no `[\w-]` after.
pub(super) fn host_bounds(before: Option<char>, after: Option<char>) -> bool {
    !before.is_some_and(|c| c.is_alphanumeric() || matches!(c, '_' | '.' | '-'))
        && !after.is_some_and(|c| c.is_alphanumeric() || matches!(c, '_' | '-'))
}

pub(super) fn ipv4() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r"(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})")
}

const ALLOW_IPV4_PREFIXES: [&str; 6] = [
    "127.",
    "0.0.0.0",
    "255.255.255.255",
    "192.0.2.",
    "198.51.100.",
    "203.0.113.",
];

/// True when an IPv4-shaped match is reported: in bounds, every octet <= 255, not allowed.
pub(super) fn ipv4_reported(text: &str, start: usize, end: usize) -> bool {
    let before = text[..start].chars().next_back();
    let mut rest = text[end..].chars();
    let (next, second) = (rest.next(), rest.next());
    if before.is_some_and(|c| c.is_ascii_digit() || c == '.')
        || next.is_some_and(|c| c.is_ascii_digit())
        || (next == Some('.') && second.is_some_and(|c| c.is_ascii_digit()))
    {
        return false;
    }
    let value = &text[start..end];
    let in_range = value
        .split('.')
        .all(|o| o.parse::<u16>().is_ok_and(|n| n <= 255));
    in_range && !ALLOW_IPV4_PREFIXES.iter().any(|p| value.starts_with(p))
}

/// Full and compressed IPv6 forms; a compressed form needs a digit (`db::add` is code).
pub(super) fn ipv6() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(
        &R,
        r"(?i)(?:[0-9a-f]{1,4}:){7}[0-9a-f]{1,4}|(?:[0-9a-f]{1,4}:){1,7}:(?:[0-9a-f]{1,4}(?::[0-9a-f]{1,4}){0,6})?|::(?:[0-9a-f]{1,4}:){1,6}[0-9a-f]{1,4}|::(?:ffff:)?\d{1,3}(?:\.\d{1,3}){3}",
    )
}

/// True when an IPv6-shaped match is reported: no `[\w:]` around it, a digit in it, and not
/// loopback or the documentation range `2001:db8::/32`.
pub(super) fn ipv6_reported(text: &str, start: usize, end: usize) -> bool {
    let word_or_colon = |c: char| c.is_alphanumeric() || c == '_' || c == ':';
    if text[..start].chars().next_back().is_some_and(word_or_colon)
        || text[end..].chars().next().is_some_and(word_or_colon)
    {
        return false;
    }
    let value = &text[start..end];
    if !value.bytes().any(|b| b.is_ascii_digit()) {
        return false;
    }
    match value.parse::<Ipv6Addr>() {
        Ok(addr) => {
            let s = addr.segments();
            !(addr == Ipv6Addr::LOCALHOST || (s[0] == 0x2001 && s[1] == 0x0db8))
        }
        Err(_) => true,
    }
}

pub(super) fn email() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r"[A-Za-z0-9._%+-]+@((?:[A-Za-z0-9-]+\.)+[A-Za-z]{2,})")
}

pub(super) fn email_allowed(domain: &str) -> bool {
    let d = domain.to_ascii_lowercase();
    ["example.com", "example.org", "example.net"].contains(&d.as_str())
        || [".invalid", ".test", ".example"]
            .iter()
            .any(|s| d.ends_with(s))
}

/// Claude Code / opencode session ids and organisation ids.
pub(super) fn ids() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r"\b(?:(session|ses)|(org))_[A-Za-z0-9]{16,}")
}

/// Known token formats, bearer values and quoted credential assignments (scan rule
/// `token-shape`); a private-key header alone counts too, its block is cut whole earlier.
pub(super) fn tokens() -> &'static [Regex] {
    static R: OnceLock<Vec<Regex>> = OnceLock::new();
    R.get_or_init(|| {
        [
            r"gh[pousr]_[A-Za-z0-9]{30,}",
            r"github_pat_[A-Za-z0-9_]{30,}",
            r"glpat-[A-Za-z0-9_-]{16,}",
            r"\bsk-(?:ant-|proj-)?[A-Za-z0-9_-]{20,}",
            r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b",
            r"\bxox[abprs]-[A-Za-z0-9-]{10,}",
            r"\bAIza[0-9A-Za-z_-]{30,}",
            r"-----BEGIN [A-Z ]*PRIVATE KEY-----",
            r"\beyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}",
            r"(?i)\bbearer\s+[A-Za-z0-9._~+/-]{24,}",
            r#"(?i)\b(?:token|secret|api[_-]?key|passw(?:or)?d)\b["']?\s*[:=]\s*["'][A-Za-z0-9._~+/=-]{20,}["']"#,
        ]
        .iter()
        .map(|p| Regex::new(p).expect("token pattern compiles"))
        .collect()
    })
}

pub(super) fn pem_block() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(
        &R,
        r"(?s)-----BEGIN [A-Z ]*PRIVATE KEY-----.*?-----END [A-Z ]*PRIVATE KEY-----",
    )
}

pub(super) fn long_hex() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r"\b[0-9a-fA-F]{32,}\b")
}

/// Secret words: the scan reports long hex only on a line naming one as a whole word.
fn secret_word() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(
        &R,
        r"(?i)secrets?|tokens?|api[_-]?keys?|passw(?:or)?ds?|private|credentials?|auth",
    )
}

/// True when `line` names a secret word whole: no letter, digit or `-` next to it (`_` is a
/// separator, so `GITHUB_TOKEN` counts and `author`, `AUTH-DOOR` or `token-shape` do not).
pub(super) fn names_secret(line: &str) -> bool {
    let joined = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '-');
    secret_word().find_iter(line).any(|m| {
        !joined(line[..m.start()].chars().next_back()) && !joined(line[m.end()..].chars().next())
    })
}

/// The commit ids a decisions-log GO row binds (its `GO-HEAD` and `merged as` sha); empty for
/// any other line.
pub(super) fn go_commit_ids(line: &str) -> Vec<&str> {
    static R: OnceLock<Regex> = OnceLock::new();
    if !line.starts_with("| D-") {
        return Vec::new();
    }
    re(&R, r"\b(?:GO-HEAD|merged as) ([0-9a-f]{40})\b")
        .captures_iter(line)
        .filter_map(|c| c.get(1).map(|m| m.as_str()))
        .collect()
}

pub(super) fn entropy_candidate() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r"[A-Za-z0-9_+/=-]{28,}")
}

fn entropy(token: &str) -> f64 {
    let mut counts: std::collections::HashMap<char, f64> = std::collections::HashMap::new();
    let mut total = 0.0_f64;
    for c in token.chars() {
        *counts.entry(c).or_insert(0.0) += 1.0;
        total += 1.0;
    }
    counts
        .values()
        .map(|n| -(n / total) * (n / total).log2())
        .sum()
}

/// The scan's `high-entropy` rule for one non-hex candidate: mixed case with a digit
/// (entropy >= 4.0), or one case with a digit and length >= 32 (entropy >= 4.2).
pub(super) fn high_entropy(token: &str) -> bool {
    if token.len() < 28 || token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    let lo = token.bytes().any(|b| b.is_ascii_lowercase());
    let up = token.bytes().any(|b| b.is_ascii_uppercase());
    let dg = token.bytes().any(|b| b.is_ascii_digit());
    if lo && up && dg {
        entropy(token) >= 4.0
    } else {
        dg && (lo || up) && token.len() >= 32 && entropy(token) >= 4.2
    }
}

pub(super) fn credential_shape() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r"\w+/\w{6,}")
}

pub(super) fn credential_word() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r"(?i)credential|password|passwd|pwd|login")
}

/// credential_guard's path exemption: the `[^\s,;]+` token around the match, stripped of
/// quotes and brackets (and trailing `.,;:`), has two `/`, only `[\w./-]`, and an extension.
pub(super) fn path_like(line: &str, start: usize, end: usize) -> bool {
    let is_sep = |c: char| c.is_whitespace() || c == ',' || c == ';';
    let from = line[..start].rfind(is_sep).map_or(0, |i| i + 1);
    let to = line[end..].find(is_sep).map_or(line.len(), |i| end + i);
    let enclosers: &[char] = &['"', '\'', '`', '(', ')', '[', ']', '{', '}', '<', '>'];
    let token = line[from..to]
        .trim_start_matches(enclosers)
        .trim_end_matches(|c: char| enclosers.contains(&c) || ".,;:".contains(c));
    let last = token.rsplit('/').next().unwrap_or("");
    let ext = last.rsplit_once('.').is_some_and(|(_, e)| {
        (1..=5).contains(&e.len()) && e.chars().all(|c| c.is_ascii_alphanumeric())
    });
    token.matches('/').count() >= 2
        && token
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '.' | '/' | '-'))
        && ext
}
