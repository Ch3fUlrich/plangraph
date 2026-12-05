//! Scrub text for the public repository: every value the public scan reports becomes a
//! placeholder, so the D-ids and the sentences around them survive.
//!
//! Placeholders: `<user-path>`, `<host>`, `<ip>`, `<email>`, `<session-id>`, `<org-id>`,
//! `<private>` (a private word), the category placeholders of a private map, and
//! `[REDACTED]` for token shapes, unknown long hex and credential shapes. A known commit id
//! stays whole, or keeps its 12-hex abbreviation on a line naming a secret; a path the
//! entropy rule reports keeps its last segment (`…/name`).
//!
//! Private inputs (host patterns, word list, map, known commits) are read at run time and
//! never stored here. `pg_worker_core::redact` is not used: it masks every 40+ character
//! alphanumeric run, which would erase the item keys and paths the ledger is made of.
use super::detect;
use regex::Regex;
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// What the scrubber replaces beyond the public patterns.
#[derive(Default)]
pub struct Rules {
    hosts: Vec<Regex>,
    words: Vec<(Regex, bool)>,
    map: Vec<(Regex, String)>,
    commits: BTreeSet<String>,
    /// Treat every 40-hex value as a commit id (the check of already scrubbed text).
    all_commits: bool,
}

const REDACTED: &str = "[REDACTED]";

impl Rules {
    /// Public patterns only, every full sha accepted: what `decisions check` and new rows use.
    pub fn check() -> Self {
        Rules {
            all_commits: true,
            ..Rules::default()
        }
    }

    /// Host patterns (regex), private words (`re:` prefix = regex, else whole-token literal,
    /// both case-insensitive), placeholder map `(regex, placeholder)` and known commit ids.
    pub fn from_parts(
        hosts: &[&str],
        words: &[&str],
        map: &[(&str, &str)],
        commits: &[&str],
    ) -> Result<Self, String> {
        let ci = |p: &str| Regex::new(&format!("(?i){p}")).map_err(|e| e.to_string());
        Ok(Rules {
            hosts: hosts.iter().map(|h| ci(h)).collect::<Result<_, _>>()?,
            words: words
                .iter()
                .map(|w| match w.strip_prefix("re:") {
                    Some(p) => ci(p).map(|r| (r, false)),
                    None => ci(&regex::escape(w)).map(|r| (r, true)),
                })
                .collect::<Result<_, _>>()?,
            map: map
                .iter()
                .map(|(f, w)| ci(f).map(|r| (r, (*w).to_owned())))
                .collect::<Result<_, _>>()?,
            commits: commits
                .iter()
                .map(|c| c.trim().to_ascii_lowercase())
                .collect(),
            all_commits: false,
        })
    }

    /// Load the private inputs: a scrub rules TOML (`[scrub] hostname_patterns`), a word list
    /// (one entry per line, `#` comments), a map TOML (`[[map]] find, with`) and a file of
    /// known commit ids (one per line). Every input is optional.
    pub fn load(
        rules: Option<&Path>,
        words: Option<&Path>,
        map: Option<&Path>,
        commits: Option<&Path>,
    ) -> Result<Self, String> {
        let read =
            |p: &Path| std::fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()));
        let hosts: Vec<String> = match rules {
            Some(p) => {
                let doc: toml::Value = toml::from_str(&read(p)?).map_err(|e| e.to_string())?;
                doc.get("scrub")
                    .and_then(|s| s.get("hostname_patterns"))
                    .and_then(|v| v.as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|v| v.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default()
            }
            None => Vec::new(),
        };
        let lines = |text: String| -> Vec<String> {
            text.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
                .map(str::to_owned)
                .collect()
        };
        let words = match words {
            Some(p) => lines(read(p)?),
            None => Vec::new(),
        };
        let map: Vec<(String, String)> = match map {
            Some(p) => {
                let doc: toml::Value = toml::from_str(&read(p)?).map_err(|e| e.to_string())?;
                let entries = doc
                    .get("map")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                entries
                    .iter()
                    .map(|e| {
                        match (
                            e.get("find").and_then(|v| v.as_str()),
                            e.get("with").and_then(|v| v.as_str()),
                        ) {
                            (Some(f), Some(w)) => Ok((f.to_owned(), w.to_owned())),
                            _ => Err("map entry needs find and with".to_owned()),
                        }
                    })
                    .collect::<Result<_, _>>()?
            }
            None => Vec::new(),
        };
        let commits = match commits {
            Some(p) => lines(read(p)?),
            None => Vec::new(),
        };
        let map_refs: Vec<(&str, &str)> =
            map.iter().map(|(f, w)| (f.as_str(), w.as_str())).collect();
        Rules::from_parts(&strs(&hosts), &strs(&words), &map_refs, &strs(&commits))
    }

    /// Rules for new log rows: the private inputs of the pre-push scan (`row_inputs`) and every
    /// full sha kept. An input named by the environment must exist.
    pub fn for_rows() -> Result<Self, String> {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let (rules, words, map) = row_inputs(&|k| std::env::var_os(k), home.as_deref());
        let mut out = Rules::load(rules.as_deref(), words.as_deref(), map.as_deref(), None)?;
        out.all_commits = true;
        Ok(out)
    }

    fn commit(&self, hex: &str) -> bool {
        hex.len() == 40 && (self.all_commits || self.commits.contains(&hex.to_ascii_lowercase()))
    }
}

/// Private scrub inputs for new rows: `PLANGRAPH_SCRUB_RULES`, `PLANGRAPH_SCRUB_WORDS` (else
/// `~/.config/plangraph/scrub-words.txt`, the pre-push list) and `PLANGRAPH_SCRUB_MAP` (else
/// `~/.config/plangraph/scrub-map.toml`). An empty variable counts as unset; a default that
/// does not exist is skipped.
pub fn row_inputs(
    env: &dyn Fn(&str) -> Option<OsString>,
    home: Option<&Path>,
) -> (Option<PathBuf>, Option<PathBuf>, Option<PathBuf>) {
    let pick = |key: &str, default: Option<&str>| {
        env(key)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                let path = home?.join(".config/plangraph").join(default?);
                path.is_file().then_some(path)
            })
    };
    (
        pick("PLANGRAPH_SCRUB_RULES", None),
        pick("PLANGRAPH_SCRUB_WORDS", Some("scrub-words.txt")),
        pick("PLANGRAPH_SCRUB_MAP", Some("scrub-map.toml")),
    )
}

fn strs(values: &[String]) -> Vec<&str> {
    values.iter().map(String::as_str).collect()
}

/// Scrub `text` until it no longer changes (one pass can bring a credential shape within
/// reach of its word); the result is stable under a second call.
pub fn scrub(text: &str, rules: &Rules) -> String {
    let mut current = text.to_owned();
    for _ in 0..6 {
        let blocks = detect::pem_block().replace_all(&current, REDACTED);
        let next: String = blocks
            .split_inclusive('\n')
            .map(|l| scrub_line(l, rules))
            .collect();
        if next == current {
            break;
        }
        current = next;
    }
    current
}

/// 1-based numbers of the lines `scrub` would change.
pub fn changed_lines(text: &str, rules: &Rules) -> Vec<usize> {
    text.split_inclusive('\n')
        .enumerate()
        .filter(|(_, line)| scrub(line, rules) != *line)
        .map(|(n, _)| n + 1)
        .collect()
}

/// Replace the matches of `re` for which `with` returns a replacement.
fn replace(
    text: &str,
    re: &Regex,
    mut with: impl FnMut(&str, &regex::Captures) -> Option<String>,
) -> String {
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    for caps in re.captures_iter(text) {
        let m = caps.get(0).expect("group 0");
        if let Some(value) = with(text, &caps) {
            out.push_str(&text[copied..m.start()]);
            out.push_str(&value);
            copied = m.end();
        }
    }
    out.push_str(&text[copied..]);
    out
}

fn scrub_line(line: &str, rules: &Rules) -> String {
    let mut s = line.to_owned();
    for (re, with) in &rules.map {
        s = re.replace_all(&s, with.as_str()).into_owned();
    }
    s = replace(&s, detect::home(), |_, c| {
        let name = (1..=4).find_map(|i| c.get(i)).map_or("", |m| m.as_str());
        (!detect::ALLOW_HOME_NAMES.contains(&name.to_ascii_lowercase().as_str()))
            .then(|| "<user-path>".to_owned())
    });
    for re in &rules.hosts {
        s = re.replace_all(&s, "<host>").into_owned();
    }
    s = replace(&s, detect::host_suffix(), |t, c| {
        let m = c.get(0).expect("group 0");
        detect::host_bounds(
            t[..m.start()].chars().next_back(),
            t[m.end()..].chars().next(),
        )
        .then(|| "<host>".to_owned())
    });
    for (re, whole_token) in &rules.words {
        s = replace(&s, re, |t, c| {
            let m = c.get(0).expect("group 0");
            let alnum = |ch: Option<char>| ch.is_some_and(char::is_alphanumeric);
            let bounded = !*whole_token
                || !(alnum(t[..m.start()].chars().next_back())
                    || alnum(t[m.end()..].chars().next()));
            bounded.then(|| "<private>".to_owned())
        });
    }
    s = replace(&s, detect::ipv4(), |t, c| {
        let m = c.get(0).expect("group 0");
        detect::ipv4_reported(t, m.start(), m.end()).then(|| "<ip>".to_owned())
    });
    s = replace(&s, detect::ipv6(), |t, c| {
        let m = c.get(0).expect("group 0");
        detect::ipv6_reported(t, m.start(), m.end()).then(|| "<ip>".to_owned())
    });
    s = replace(&s, detect::email(), |_, c| {
        (!detect::email_allowed(&c[1])).then(|| "<email>".to_owned())
    });
    s = replace(&s, detect::ids(), |_, c| {
        Some(
            if c.get(1).is_some() {
                "<session-id>"
            } else {
                "<org-id>"
            }
            .to_owned(),
        )
    });
    for re in detect::tokens() {
        s = re.replace_all(&s, REDACTED).into_owned();
    }
    s = scrub_hex(&s, rules);
    s = replace(&s, detect::entropy_candidate(), |_, c| shorten(&c[0]));
    scrub_credentials(&s)
}

/// Long hex: a known commit, a `run-` id or a `sha256` digest stays (12-hex abbreviation on a
/// line naming a secret word, where the scan reports long hex, except a GO row's GO-HEAD and
/// `merged as` ids); any other value is redacted.
fn scrub_hex(line: &str, rules: &Rules) -> String {
    let secretish = detect::names_secret(line);
    let go_ids = detect::go_commit_ids(line);
    replace(line, detect::long_hex(), |t, c| {
        let m = c.get(0).expect("group 0");
        let hex = m.as_str();
        let before = &t[..m.start()];
        let digest = before.to_ascii_lowercase();
        let kept = rules.commit(hex)
            || (hex.len() == 32 && before.ends_with("run-"))
            || (hex.len() == 64
                && ["sha256", "sha256 ", "sha256:", "sha256="]
                    .iter()
                    .any(|p| digest.ends_with(p)));
        let shorten = secretish && !go_ids.contains(&hex);
        Some(match (kept, shorten) {
            (false, _) => REDACTED.to_owned(),
            (true, true) => hex[..12].to_owned(),
            (true, false) => return None,
        })
    })
}

/// An entropy-flagged path keeps its last segment (`…/name`, or `…name` when the slash would
/// make `/name` a flagged token itself); any other flagged token is redacted.
fn shorten(token: &str) -> Option<String> {
    if !detect::high_entropy(token) {
        return None;
    }
    let last = token.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    let slashed = format!("/{last}");
    Some(
        if !token.contains('/') || last.is_empty() || detect::high_entropy(last) {
            REDACTED.to_owned()
        } else if detect::high_entropy(&slashed) {
            format!("…{last}")
        } else {
            format!("…{slashed}")
        },
    )
}

/// Redact user-slash-secret shapes within 120 characters of a credential word, except inside
/// a file path (credential_guard.find_shapes).
fn scrub_credentials(line: &str) -> String {
    let chars = |byte: usize| line[..byte].chars().count();
    let words: Vec<(usize, usize)> = detect::credential_word()
        .find_iter(line)
        .map(|m| (chars(m.start()), chars(m.end())))
        .collect();
    if words.is_empty() {
        return line.to_owned();
    }
    replace(line, detect::credential_shape(), |t, c| {
        let m = c.get(0).expect("group 0");
        let (start, end) = (chars(m.start()), chars(m.end()));
        let near = words
            .iter()
            .any(|&(a, b)| a <= end + 120 && b + 120 >= start);
        (near && !detect::path_like(t, m.start(), m.end())).then(|| REDACTED.to_owned())
    })
}
