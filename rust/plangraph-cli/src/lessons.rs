//! Search the lesson archive and record new recurrences in Keeper.

mod reopen;

use crate::ci_watch::keeper::{self, SliceKeeper};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

const USAGE: &str = "usage: plangraph lessons search <terms...> [--limit N] [--catalogue PATH] | \
lessons seen <key> --note <text> [--catalogue PATH]";
const CATALOGUE: &str = "lessons/catalogue.jsonl";
const DEFAULT_LIMIT: usize = 10;
/// The recurrence count at which `seen` prints the keeper command that reopens the lesson.
const REOPEN_AT: u32 = 2;

/// Every line must carry these keys; `null` is allowed where the struct holds an `Option`.
pub const REQUIRED: [&str; 11] = [
    "key",
    "title",
    "symptom",
    "cause",
    "fix",
    "enforced_by",
    "keeper_state",
    "class",
    "merged_into",
    "first_seen",
    "recurrences",
];
const NON_EMPTY: [&str; 7] = [
    "key",
    "title",
    "symptom",
    "cause",
    "fix",
    "keeper_state",
    "class",
];

/// One read-only catalogue line with historical occurrence data.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Lesson {
    pub key: String,
    pub title: String,
    pub symptom: String,
    pub cause: String,
    pub fix: String,
    pub enforced_by: Option<String>,
    pub keeper_state: String,
    pub class: String,
    pub merged_into: Option<String>,
    pub first_seen: Option<String>,
    pub recurrences: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

/// Parse the whole catalogue; an error names the 1-based line and the field at fault.
pub fn parse_catalogue(text: &str) -> Result<Vec<Lesson>, String> {
    text.lines()
        .enumerate()
        .map(|(index, line)| {
            parse_line(line).map_err(|reason| format!("line {}: {reason}", index + 1))
        })
        .collect()
}

fn parse_line(line: &str) -> Result<Lesson, String> {
    let value: Value = serde_json::from_str(line).map_err(|error| error.to_string())?;
    let object = value.as_object().ok_or("not a JSON object")?;
    if let Some(missing) = REQUIRED.iter().find(|field| !object.contains_key(**field)) {
        return Err(format!("missing field {missing}"));
    }
    if let Some(empty) = NON_EMPTY.iter().find(|field| {
        object[**field]
            .as_str()
            .is_some_and(|text| text.trim().is_empty())
    }) {
        return Err(format!("empty field {empty}"));
    }
    serde_json::from_value(value).map_err(|error| error.to_string())
}

pub fn run(args: &[String]) -> i32 {
    let (catalogue, rest) = match split_catalogue(args) {
        Ok(found) => found,
        Err(reason) => return usage(&reason),
    };
    match rest.split_first() {
        Some((command, terms)) if command == "search" => catalogue
            .map_or_else(find_catalogue, Ok)
            .map_or_else(|reason| usage(&reason), |path| search_cli(&path, terms)),
        Some((command, rest)) if command == "seen" => seen_cli(catalogue.as_deref(), rest),
        _ => usage("missing command"),
    }
}

fn usage(reason: &str) -> i32 {
    eprintln!("lessons: {reason}\n{USAGE}");
    2
}

/// Take the optional catalogue path out of the command arguments.
fn split_catalogue(args: &[String]) -> Result<(Option<PathBuf>, Vec<String>), String> {
    let mut rest = Vec::new();
    let mut catalogue = None;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--catalogue" {
            catalogue = Some(PathBuf::from(
                iter.next().ok_or("--catalogue needs a path")?,
            ));
        } else {
            rest.push(arg.clone());
        }
    }
    Ok((catalogue, rest))
}

fn find_catalogue() -> Result<PathBuf, String> {
    let cwd = std::env::current_dir().map_err(|error| error.to_string())?;
    cwd.ancestors()
        .map(|dir| dir.join(CATALOGUE))
        .find(|path| path.is_file())
        .ok_or_else(|| format!("no {CATALOGUE} above the working directory; pass --catalogue"))
}

fn load(path: &Path) -> Result<Vec<Lesson>, String> {
    let text =
        std::fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))?;
    parse_catalogue(&text).map_err(|reason| format!("{}: {reason}", path.display()))
}

fn search_cli(catalogue: &Path, args: &[String]) -> i32 {
    let mut terms = Vec::new();
    let mut limit = DEFAULT_LIMIT;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--limit" {
            match iter.next().and_then(|value| value.parse().ok()) {
                Some(value) => limit = value,
                None => return usage("--limit needs a number"),
            }
        } else {
            terms.extend(arg.split_whitespace().map(str::to_lowercase));
        }
    }
    if terms.is_empty() {
        return usage("search needs at least one term");
    }
    let mut lessons = match load(catalogue) {
        Ok(lessons) => lessons,
        Err(reason) => return usage(&reason),
    };
    if let Ok(counts) = keeper_http().and_then(|http| http.incident_counts()) {
        for lesson in &mut lessons {
            if let Some(count) = counts.get(&lesson.key) {
                lesson.recurrences = *count;
            }
        }
    }
    let ranked = rank(&lessons, &terms);
    if ranked.is_empty() {
        eprintln!("lessons: no lesson matches {}", terms.join(" "));
        return 1;
    }
    for (place, lesson) in ranked.iter().take(limit).enumerate() {
        print!("{}", render(place + 1, lesson));
    }
    0
}

/// Rank by the number of distinct terms found, then by where they were found: title and key
/// weigh 3, symptom and cause 2, fix 1. Entries matching no term are dropped.
pub fn rank<'a>(lessons: &'a [Lesson], terms: &[String]) -> Vec<&'a Lesson> {
    let mut scored: Vec<(usize, usize, &Lesson)> = lessons
        .iter()
        .filter_map(|lesson| {
            let fields: [(String, usize); 5] = [
                (lesson.title.to_lowercase(), 3),
                (lesson.key.to_lowercase(), 3),
                (lesson.symptom.to_lowercase(), 2),
                (lesson.cause.to_lowercase(), 2),
                (lesson.fix.to_lowercase(), 1),
            ];
            let mut matched = 0;
            let mut weight = 0;
            for term in terms {
                let found: usize = fields
                    .iter()
                    .filter(|(text, _)| text.contains(term.as_str()))
                    .map(|(_, w)| w)
                    .sum();
                if found > 0 {
                    matched += 1;
                    weight += found;
                }
            }
            (matched > 0).then_some((matched, weight, lesson))
        })
        .collect();
    scored.sort_by(|a, b| {
        (b.0, b.1, b.2.recurrences)
            .cmp(&(a.0, a.1, a.2.recurrences))
            .then_with(|| a.2.key.cmp(&b.2.key))
    });
    scored.into_iter().map(|(_, _, lesson)| lesson).collect()
}

fn render(place: usize, lesson: &Lesson) -> String {
    let mut out = format!(
        "{place}. {} ({}, {}, seen {}x)\n   title: {}\n   cause: {}\n   fix: {}\n   enforced_by: {}\n",
        lesson.key,
        lesson.keeper_state,
        lesson.class,
        lesson.recurrences,
        lesson.title,
        lesson.cause,
        lesson.fix,
        lesson.enforced_by.as_deref().unwrap_or("none"),
    );
    if let Some(target) = &lesson.merged_into {
        out.push_str(&format!("   merged_into: {target}\n"));
    }
    out
}

/// Record a recurrence through Keeper and render any lifecycle follow-up.
fn seen_cli(catalogue: Option<&Path>, args: &[String]) -> i32 {
    let (key, note) = match args {
        [key, flag, note] if flag == "--note" && !note.trim().is_empty() => (key, note),
        [flag, note, key] if flag == "--note" && !note.trim().is_empty() => (key, note),
        _ => return usage("seen needs <key> --note <text>"),
    };
    match seen(catalogue, key, note.trim()) {
        Ok(lesson) => {
            println!("{} recurrences {}", lesson.key, lesson.recurrences);
            if matches!(lesson.keeper_state.as_str(), "done" | "cancelled")
                || (lesson.keeper_state == "in_review" && lesson.recurrences >= REOPEN_AT)
            {
                println!("reopen: {}", reopen::command(&lesson, note));
            }
            0
        }
        Err(reason) => {
            eprintln!("lessons: {reason}");
            1
        }
    }
}

/// Append an incident to an active Keeper item. Locked items return a successor proposal.
fn seen(catalogue: Option<&Path>, key: &str, note: &str) -> Result<Lesson, String> {
    let archive = catalogue
        .map(Path::to_owned)
        .or_else(|| find_catalogue().ok())
        .and_then(|path| load(&path).ok())
        .unwrap_or_default();
    let key = if key.contains(':') {
        key
    } else {
        &archive[find(&archive, key)?].key
    };
    let mut http = keeper_http()?;
    let item = http
        .show(key)?
        .ok_or_else(|| format!("{key} is unknown to Keeper"))?;
    let canonical = item["key"]
        .as_str()
        .filter(|key| pg_worker_core::run::record::valid_item_key(key))
        .ok_or("keeper did not supply the item key")?;
    let state = item["state"]
        .as_str()
        .ok_or("keeper did not supply the item state")?;
    let recurrences = keeper::incident_count(&item)?
        .checked_add(1)
        .ok_or("too many incidents")?;
    if !matches!(state, "done" | "cancelled") {
        http.incident(canonical, note)?;
    }
    let mut lesson = archive
        .into_iter()
        .find(|lesson| lesson.key == canonical)
        .unwrap_or_else(|| from_keeper(canonical, &item));
    lesson.keeper_state = state.to_owned();
    lesson.recurrences = recurrences;
    Ok(lesson)
}

/// Connect using the same Keeper settings as the other CLI writers.
fn keeper_http() -> Result<keeper::Http, String> {
    let env = ["PG_URL", "PG_TOKEN_FILE"]
        .into_iter()
        .filter_map(|name| {
            std::env::var(name)
                .ok()
                .map(|value| (name.to_owned(), value))
        })
        .collect();
    keeper::http(&env)
}

/// Supply the successor text for an item that exists only in Keeper.
fn from_keeper(key: &str, item: &Value) -> Lesson {
    let description = item["description"].as_str().unwrap_or_default();
    Lesson {
        key: key.to_owned(),
        title: item["title"].as_str().unwrap_or(key).to_owned(),
        symptom: description.to_owned(),
        cause: description.to_owned(),
        fix: item["done_criteria"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        enforced_by: None,
        keeper_state: String::new(),
        class: String::new(),
        merged_into: None,
        first_seen: None,
        recurrences: 0,
        notes: Vec::new(),
    }
}

/// Resolve a legacy bare lesson ID using the archive.
fn find(lessons: &[Lesson], key: &str) -> Result<usize, String> {
    if let Some(index) = lessons.iter().position(|lesson| lesson.key == key) {
        return Ok(index);
    }
    let suffix = format!(":{key}");
    let hits: Vec<usize> = lessons
        .iter()
        .enumerate()
        .filter(|(_, lesson)| !key.contains(':') && lesson.key.ends_with(&suffix))
        .map(|(index, _)| index)
        .collect();
    match hits.as_slice() {
        [index] => Ok(*index),
        [] => Err(format!("{key} is not in the catalogue")),
        _ => Err(format!("{key} names several lessons; give the full key")),
    }
}
