//! Shared memory for agents without MCP: a bounded recall brief the launcher
//! injects into a prompt, and a typed submission of envelopes the agent wrote.
//! Both go through `Memory`, so validation, secret refusal and read-back are the
//! same as for every other caller.
use crate::{
    io::{Error, Memory, Transport},
    Capabilities, Envelope,
};
use serde::Serialize;

pub const DEFAULT_MAX_BYTES: usize = 6000;
pub const MAX_SUBMIT_LINES: usize = 100;
const MAX_HOOK_CHARS: usize = 200;
pub const HEADER: &str = "OG-MEMORY RECALL";

fn kind_rank(kind: &str) -> u8 {
    match kind {
        "Rule" => 0,
        "Decision" => 1,
        "Preference" => 2,
        _ => 3,
    }
}

/// One line per fact: the frontmatter description of an imported file, else the
/// first non-empty content line, cut to 200 characters.
fn hook(content: &str) -> String {
    let description = content.strip_prefix("---").and_then(|rest| {
        rest.lines()
            .take_while(|l| l.trim_end() != "---")
            .find_map(|l| l.strip_prefix("description:"))
    });
    let line = description
        .map(|d| d.trim().trim_matches('"').to_owned())
        .or_else(|| {
            content
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty() && *l != "---")
                .map(str::to_owned)
        })
        .unwrap_or_default();
    line.chars().take(MAX_HOOK_CHARS).collect()
}

/// Current facts of `global` and `project` (superseded versions omitted), with
/// the graph commit each was read at, cut to `max_bytes`. Any read failure is an
/// error: an empty brief must never stand in for an unavailable one.
pub fn brief<T: Transport>(
    m: &mut Memory<T>,
    project: &str,
    max_bytes: usize,
) -> Result<String, Error> {
    let mut scopes = vec!["global"];
    if project != "global" {
        scopes.push(project);
    }
    let mut facts: Vec<Envelope> = Vec::new();
    let mut commits = Vec::new();
    for scope in scopes {
        let recall = m.recall(scope)?;
        commits.push(format!("{scope}@{}", recall.graph_commit));
        facts.extend(recall.saved);
    }
    facts.sort_by(|a, b| {
        (kind_rank(&a.kind), &a.project, &a.slug).cmp(&(kind_rank(&b.kind), &b.project, &b.slug))
    });
    let footer = format!(
        "More: og-memory recall --scope project --project {project} (add --history true for superseded versions).\n"
    );
    let commits = commits.join(",");
    // Header digits are bounded by 40 bytes: two counts of at most 20 digits.
    let fixed = HEADER.len() + " commits= facts= shown=\n".len() + 40 + commits.len();
    let mut body = String::new();
    let mut shown = 0;
    for f in &facts {
        let line = format!(
            "- [{} {}] {}: {}\n",
            f.kind,
            f.project,
            f.slug,
            hook(&f.content)
        );
        if fixed + INTRO.len() + body.len() + line.len() + footer.len() > max_bytes {
            break;
        }
        body.push_str(&line);
        shown += 1;
    }
    Ok(format!(
        "{HEADER} commits={commits} facts={} shown={shown}\n{INTRO}{body}{footer}",
        facts.len()
    ))
}
const INTRO: &str =
    "Shared-memory recall (not a rule source; rules live in the repository and the keeper).\n";

#[derive(Debug, Default, Serialize, PartialEq, Eq)]
pub struct SubmitReport {
    pub verified: usize,
    pub blocked: Vec<(usize, String)>,
}
impl SubmitReport {
    /// 0 all verified, 2 content refusals only, 1 any transport failure.
    pub fn exit_code(&self) -> i32 {
        let transport = self.blocked.iter().any(|(_, reason)| {
            !(reason.starts_with("Refused")
                || reason == "InvalidEnvelope"
                || reason == "InvalidScope"
                || reason == "TooManyLines")
        });
        if transport {
            1
        } else {
            i32::from(!self.blocked.is_empty()) * 2
        }
    }
}

/// Submit one envelope per line. Only `project` and `global` are writable from a
/// run of `project`; lines past the bound are refused, not silently dropped.
pub fn submit<T: Transport>(
    m: &mut Memory<T>,
    caps: &Capabilities,
    project: &str,
    text: &str,
) -> SubmitReport {
    let mut report = SubmitReport::default();
    for (index, line) in text.lines().filter(|l| !l.trim().is_empty()).enumerate() {
        let number = index + 1;
        if index >= MAX_SUBMIT_LINES {
            report.blocked.push((number, "TooManyLines".into()));
            continue;
        }
        let Ok(e) = serde_json::from_str::<Envelope>(line) else {
            report.blocked.push((number, "InvalidEnvelope".into()));
            continue;
        };
        if e.project != project && e.project != "global" {
            report.blocked.push((number, "InvalidScope".into()));
            continue;
        }
        match m.remember(&e.project, &e, caps) {
            Ok(_) => report.verified += 1,
            Err(err) => report.blocked.push((number, format!("{err:?}"))),
        }
    }
    report
}

#[cfg(test)]
#[path = "legs_tests.rs"]
mod tests;
