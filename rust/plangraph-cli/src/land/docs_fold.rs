//! Fold tracked per-item fragments into the references recognized by both docs maps.
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;

use super::docs_fold_git as git;

pub(super) const AREAS: [(&str, &str); 3] = [
    ("contributing", "CONTRIBUTING.md"),
    ("keeper", "docs/KEEPER.md"),
    ("spawner", "docs/SPAWNER.md"),
];
const MAX_PROSE_LINE: usize = 600;
const USAGE: &str = "usage: plangraph land-train fold-docs --repo-dir DIR [--check 1 | --measure BASE..HEAD | --train PR --base SHA --merge SHA]";

#[derive(Default)]
pub(super) struct Report {
    pub(super) paths: Vec<String>,
    pub(super) folded: usize,
    pub(super) kept: Vec<String>,
}

fn regular_file(root: &Path, relative: &str) -> Result<PathBuf, String> {
    let path = root.join(relative);
    let metadata = fs::symlink_metadata(&path).map_err(|e| format!("{relative}: {e}"))?;
    if !metadata.is_file() || !path.canonicalize().is_ok_and(|path| path.starts_with(root)) {
        return Err(format!(
            "{relative}: expected a regular file within the checkout"
        ));
    }
    Ok(path)
}

fn item_name<'a>(path: &'a str, area: &str) -> Option<&'a str> {
    let stem = path
        .strip_prefix("docs/")?
        .strip_prefix(area)?
        .strip_prefix('/')?
        .strip_suffix(".md")?;
    let mut bytes = stem.bytes();
    (bytes.next()?.is_ascii_uppercase()
        && bytes.all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_' || b == b'-'))
    .then_some(stem)
}

pub(super) fn candidates(paths: &str) -> Vec<&str> {
    let mut candidates: Vec<_> = paths
        .split('\0')
        .filter(|path| {
            AREAS
                .iter()
                .any(|(area, _)| item_name(path, area).is_some())
        })
        .collect();
    candidates.sort_unstable();
    candidates.dedup();
    candidates
}

fn caps(root: &Path) -> Result<BTreeMap<&'static str, usize>, String> {
    // Read the gate's values from the same revision as the reference files.
    let path = "tools/check_file_size.py";
    let source =
        fs::read_to_string(regular_file(root, path)?).map_err(|e| format!("{path}: {e}"))?;
    let number = |name| {
        Regex::new(&format!(
            r"(?m)^{name}[ \t]*=[ \t]*(\d+)[ \t]*(?:#[^\r\n]*)?\r?$"
        ))
        .expect("numeric constant regex")
        .captures(&source)
        .and_then(|c| c[1].parse::<usize>().ok())
        .ok_or_else(|| format!("{path}: missing or invalid {name}"))
    };
    let limit = number("LIMIT")?;
    let headroom = number("DOC_HEADROOM")?;
    let map = Regex::new(r"(?m)^DOC_CAPS\s*=\s*\{([^}]*)\}")
        .unwrap()
        .captures(&source)
        .ok_or_else(|| format!("{path}: missing DOC_CAPS"))?;
    let entry = Regex::new(r#"^\s*"([^"]+)"\s*:\s*(\d+)\s*$"#).unwrap();
    let mut caps: BTreeMap<_, _> = AREAS
        .iter()
        .map(|(_, reference)| (*reference, limit))
        .collect();
    for raw in map[1].split(',').filter(|raw| !raw.trim().is_empty()) {
        let c = entry
            .captures(raw)
            .ok_or_else(|| format!("{path}: unsupported DOC_CAPS entry {raw}"))?;
        let cap = c[2]
            .parse::<usize>()
            .ok()
            .and_then(|n| n.checked_sub(headroom))
            .ok_or_else(|| format!("{path}: invalid DOC_CAPS value for {}", &c[1]))?;
        if let Some(current) = caps.get_mut(&c[1]) {
            *current = limit.min(cap);
        }
    }
    Ok(caps)
}

fn block(item: &str, body: &str) -> String {
    let mut out = format!("<!-- fragment:{item} -->\n");
    let mut fence = None;
    for line in body.trim_matches(['\n', '\r']).lines() {
        let token = line.trim_start().chars().next();
        let width = line
            .trim_start()
            .chars()
            .take_while(|c| Some(*c) == token)
            .count();
        if matches!(token, Some('`' | '~')) && width >= 3 {
            match fence {
                None => fence = Some((token, width)),
                Some((open, count)) if open == token && width >= count => fence = None,
                _ => {}
            }
        }
        // Preserve Markdown structure and hard breaks. Plain prose uses soft line breaks.
        let plain = fence.is_none()
            && line.starts_with(char::is_alphabetic)
            && !line.ends_with("  ")
            && !line.contains(['[', ']', '`', '<', '>', '\\', '*', '_', '|', '~']);
        let mut rest = line;
        if plain {
            while let Some((limit, _)) = rest.char_indices().nth(MAX_PROSE_LINE) {
                let prefix = &rest[..limit];
                let Some(cut) = prefix
                    .rfind(". ")
                    .map(|at| at + 1)
                    .or_else(|| prefix.rfind(' '))
                else {
                    break;
                };
                out.push_str(rest[..cut].trim_end());
                out.push('\n');
                rest = rest[cut..].trim_start_matches(' ');
            }
        }
        out.push_str(rest);
        out.push('\n');
    }
    out.push_str(&format!("<!-- /fragment:{item} -->\n"));
    out
}

fn line_count(text: &str) -> usize {
    // Match the size checker's splitlines(), including CRLF and Unicode separators.
    static BREAK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\r\n|[\n\r\x0b\x0c\x1c-\x1e\u{85}\u{2028}\u{2029}]").unwrap()
    });
    let (breaks, end) = BREAK
        .find_iter(text)
        .fold((0, 0), |(count, _), matched| (count + 1, matched.end()));
    breaks + usize::from(end < text.len())
}

struct Edit {
    path: PathBuf,
    text: String,
    fragments: Vec<PathBuf>,
}

pub(super) fn fold(root: &Path, paths: &[&str], apply: bool) -> Result<Report, String> {
    let mut report = Report::default();
    if paths.is_empty() {
        return Ok(report);
    }
    let root = &root.canonicalize().map_err(|e| format!("checkout: {e}"))?;
    let caps = caps(root)?;
    let mut edits = Vec::new();
    for (area, reference) in AREAS {
        let mut fragments = paths
            .iter()
            .filter_map(|path| item_name(path, area).map(|item| (*path, item)))
            .peekable();
        if fragments.peek().is_none() {
            continue;
        }
        let path = regular_file(root, reference)?;
        let mut text = fs::read_to_string(&path).map_err(|e| format!("{reference}: {e}"))?;
        let cap = caps[reference];
        let mut remove = Vec::new();
        for (relative, item) in fragments {
            // An item-shaped symlink or other special file can match the docs map by name.
            let file = match regular_file(root, relative) {
                Ok(path) => path,
                Err(e) => {
                    report.kept.push(e);
                    continue;
                }
            };
            let body = fs::read_to_string(&file).map_err(|e| format!("{relative}: {e}"))?;
            if body.trim().is_empty()
                || body.lines().any(|line| {
                    line.trim_start().starts_with("<!-- fragment:")
                        || line.trim_start().starts_with("<!-- /fragment:")
                })
            {
                report.kept.push(format!(
                    "{relative}: empty or contains reserved fold markers"
                ));
                continue;
            }
            let wanted = block(item, &body);
            let marker = format!("<!-- fragment:{item} -->");
            if text.lines().any(|line| line == marker) {
                let exact = text
                    .match_indices(&wanted)
                    .any(|(at, _)| at == 0 || text.as_bytes()[at - 1] == b'\n');
                if !exact {
                    report.kept.push(format!(
                        "{relative}: {reference} has a different block for {item}"
                    ));
                    continue;
                }
            } else {
                let separator = if text.is_empty() || text.ends_with("\n\n") {
                    ""
                } else if text.ends_with('\n') {
                    "\n"
                } else {
                    "\n\n"
                };
                let next = format!("{text}{separator}{wanted}");
                if line_count(&next) > cap {
                    report.kept.push(format!(
                        "{relative}: {reference} would exceed its {cap}-line cap"
                    ));
                    continue;
                }
                text = next;
            }
            report.paths.push(relative.to_owned());
            report.folded += 1;
            remove.push(file);
        }
        if !remove.is_empty() {
            report.paths.push(reference.to_owned());
            edits.push(Edit {
                path,
                text,
                fragments: remove,
            });
        }
    }
    if apply {
        for edit in edits {
            write_reference(&edit.path, &edit.text)?;
            for path in edit.fragments {
                fs::remove_file(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            }
        }
    }
    Ok(report)
}

fn write_reference(path: &Path, text: &str) -> Result<(), String> {
    // Publish the complete block before removing the source so retry can verify it.
    let write = || -> std::io::Result<()> {
        let mut temp = tempfile::NamedTempFile::new_in(path.parent().expect("reference parent"))?;
        temp.as_file()
            .set_permissions(fs::metadata(path)?.permissions())?;
        temp.write_all(text.as_bytes())?;
        temp.persist(path)?;
        Ok(())
    };
    write().map_err(|e| format!("{}: {e}", path.display()))
}

pub(super) fn run(flags: &BTreeMap<String, String>) -> Result<Vec<String>, String> {
    let root = Path::new(flags.get("repo-dir").ok_or(USAGE)?);
    let flag = |name| flags.get(name).map(String::as_str);
    match (
        flag("check"),
        flag("measure"),
        flag("train"),
        flag("base"),
        flag("merge"),
        flags.len(),
    ) {
        (None, Some(range), None, None, None, 2) => git::measure(root, range),
        (None, None, Some(train), Some(base), Some(merge), 4) => {
            let train = train
                .parse::<u64>()
                .ok()
                .filter(|pr| *pr > 0)
                .ok_or(USAGE)?;
            git::prepare(root, train, base, merge)
        }
        (None, None, None, None, None, 1) | (Some("1"), None, None, None, None, 2) => {
            let tracked = git::read(root, &["ls-files", "-z", "--", "docs"])?;
            let apply = flag("check").is_none();
            let report = fold(root, &candidates(&tracked), apply)?;
            let mut lines = vec![format!(
                "{} {} fragment(s)",
                if apply { "folded" } else { "would fold" },
                report.folded
            )];
            lines.extend(
                report
                    .kept
                    .into_iter()
                    .map(|reason| format!("kept {reason}")),
            );
            Ok(lines)
        }
        _ => Err(USAGE.into()),
    }
}
