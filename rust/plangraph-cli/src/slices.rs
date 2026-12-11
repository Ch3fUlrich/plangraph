//! Validate the complete writer artifact before asking the keeper to attach new lanes.
use crate::{
    ci_watch::keeper,
    wait_files::{status_state, FileState},
};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::OpenOptions,
    io::Read,
    path::Path,
};

pub use keeper::SliceKeeper;

#[derive(Debug, Default, Serialize)]
struct Report {
    created: Vec<String>,
    existing: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    reconciled: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    edited: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    skipped: Vec<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    edit_errors: BTreeMap<String, String>,
}

fn component(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
}

fn key_reference(text: &str) -> bool {
    text.split_once(':').map_or_else(
        || component(text),
        |(project, id)| component(project) && component(id),
    )
}

fn validate(payload: &Value) -> Result<Vec<(String, Value)>, String> {
    let items = payload["items"]
        .as_array()
        .ok_or("expected an items list")?;
    let mut keys = BTreeSet::new();
    let mut validated = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let string = |field: &str| item[field].as_str().unwrap_or("").trim();
        let (project, id) = (string("project"), string("id"));
        let key = format!("{project}:{id}");
        let description = string("description");
        let why = description.strip_prefix("Why:").unwrap_or("");
        let (why, how) = why.split_once("\nHow:").unwrap_or((why, ""));
        let checks = [
            ("project", component(project) && item["project"] == project),
            ("id", component(id) && item["id"] == id),
            ("kind (lane)", item["kind"] == "lane"),
            (
                "under",
                key_reference(string("under")) && item["under"] == string("under"),
            ),
            (
                "slice_parent",
                key_reference(string("slice_parent"))
                    && item["slice_parent"] == string("slice_parent"),
            ),
            (
                "priority (integer 0–10)",
                item["priority"]
                    .as_i64()
                    .is_some_and(|n| (0..=10).contains(&n)),
            ),
            ("title", !string("title").is_empty()),
            ("description Why:", !why.trim().is_empty()),
            ("description How:", !how.trim().is_empty()),
            ("done_criteria", !string("done_criteria").is_empty()),
        ];
        let invalid: Vec<_> = checks
            .into_iter()
            .filter_map(|(field, valid)| (!valid).then_some(field))
            .collect();
        if !invalid.is_empty() {
            return Err(format!(
                "items[{}] ({:?}, {key}): missing or invalid {}",
                index,
                string("title"),
                invalid.join(", ")
            ));
        }
        if let Some(field) = item.as_object().and_then(|fields| {
            fields.keys().find(|field| {
                ![
                    "project",
                    "id",
                    "kind",
                    "under",
                    "slice_parent",
                    "priority",
                    "title",
                    "description",
                    "done_criteria",
                ]
                .contains(&field.as_str())
            })
        }) {
            return Err(format!("{key}: unexpected slice field {field:?}"));
        }
        if !keys.insert(key.clone()) {
            return Err(format!("duplicate slice {key}"));
        }
        validated.push((key, item.clone()));
    }
    Ok(validated)
}

type Definition = (String, Value);

/// Resolve existing keys and partition new definitions and revisions owned by this run.
fn inspect(
    items: &[Definition],
    keeper: &mut impl SliceKeeper,
    owned: Option<&BTreeSet<String>>,
) -> Result<(Report, Vec<Value>, Vec<Definition>), String> {
    let mut report = Report::default();
    let mut pending = Vec::new();
    let mut edits = Vec::new();
    for (key, item) in items {
        let existing = keeper
            .show(key)
            .map_err(|error| format!("{key}: {error}"))?;
        let Some(existing) = existing else {
            report.created.push(key.clone());
            pending.push(item.clone());
            continue;
        };
        let mut fields: serde_json::Map<String, Value> = ["title", "description", "done_criteria"]
            .into_iter()
            .filter(|field| existing[field] != item[field])
            .map(|field| (field.to_owned(), item[field].clone()))
            .collect();
        let can_edit =
            owned.is_some_and(|keys| keys.contains(key)) && existing["kind"] == item["kind"];
        if fields.is_empty() && existing["kind"] == item["kind"] {
            report.existing.push(key.clone());
        } else if can_edit {
            if fields.contains_key("done_criteria") {
                fields.insert(
                    "criteria_reason".into(),
                    "Apply the writer's revised slice definition.".into(),
                );
                fields.insert(
                    "criteria_evidence".into(),
                    format!("Validated deferred-slice artifact entry for {key}.").into(),
                );
            }
            edits.push((key.clone(), Value::Object(fields)));
        } else if owned.is_some() {
            report.skipped.push(key.clone());
        } else {
            return Err(format!(
                "{key}: existing keeper item has a different definition"
            ));
        }
    }
    Ok((report, pending, edits))
}

/// Reconcile this run's known revisions and publish new slices without overwriting foreign keys.
fn define(
    items: &[Definition],
    keeper: &mut impl SliceKeeper,
    owned: Option<&BTreeSet<String>>,
) -> Result<Report, String> {
    let (mut report, pending, edits) = inspect(items, keeper, owned)?;
    for (key, fields) in edits {
        match keeper.edit_definition(&key, fields) {
            Ok(()) => report.edited.push(key),
            Err(error) => {
                report.skipped.push(key.clone());
                report.edit_errors.insert(key, error);
            }
        }
    }
    if pending.is_empty() {
        return Ok(report);
    }
    if let Err(error) = keeper.create_items(pending) {
        let refusal = format!("{}: {error}", report.created.join(", "));
        let attempted: Vec<_> = items
            .iter()
            .filter(|(key, _)| report.created.contains(key))
            .cloned()
            .collect();
        return match inspect(&attempted, keeper, None) {
            Ok((confirmed, missing, _)) if missing.is_empty() => {
                report.created.clear();
                report.reconciled = confirmed.existing;
                report.existing.extend(report.reconciled.iter().cloned());
                Ok(report)
            }
            Ok(_) => Err(refusal),
            Err(read_back) => Err(format!("{refusal}. Keeper read-back failed: {read_back}")),
        };
    }
    Ok(report)
}

fn read(path: &Path) -> Result<String, String> {
    const LIMIT: u64 = 1024 * 1024;
    let mut text = String::new();
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    options
        .open(path)
        .and_then(|file| {
            if !file.metadata()?.is_file() {
                return Err(std::io::Error::other("expected a regular file"));
            }
            file.take(LIMIT + 1).read_to_string(&mut text)
        })
        .map_err(|error| format!("{}: {error}", path.display()))?;
    if text.len() as u64 > LIMIT {
        return Err(format!("{}: exceeds 1 MiB", path.display()));
    }
    Ok(text)
}

fn done_for_head(status: &str, head: &str) -> bool {
    let mut heads = status
        .lines()
        .filter_map(|line| line.strip_prefix("HEAD: "));
    status_state(status) == FileState::Done && heads.next() == Some(head) && heads.next().is_none()
}

/// Define a writer's slices, optionally requiring a DONE status for the exact writer head.
pub fn run(env: &BTreeMap<String, String>, args: &[String]) -> i32 {
    run_with_keeper(args, || keeper::http(env))
}

/// Run the slice command with a store opened only after status and input validation.
pub fn run_with_keeper<K: SliceKeeper>(
    args: &[String],
    open: impl FnOnce() -> Result<K, String>,
) -> i32 {
    let result = (|| {
        let (path, owned) = match args {
            [verb, file] if verb == "define" => (file, None),
            [verb, file, flag, status, head_flag, head, tail @ ..]
                if verb == "define" && flag == "--status" && head_flag == "--head" =>
            {
                match read(Path::new(status)) {
                    Ok(text) if done_for_head(&text, head) => {}
                    Ok(_) => return Ok(Report::default()),
                    Err(error) => return Err(error),
                }
                let owned = match tail {
                    [] => None,
                    [flag, keys] if flag == "--owned-slices" => Some(
                        serde_json::from_str::<BTreeSet<String>>(keys)
                            .map_err(|error| format!("invalid owned slice keys: {error}"))?,
                    ),
                    _ => return Err("expected --owned-slices followed by a JSON key list".into()),
                };
                (file, owned)
            }
            _ => return Err("usage: plangraph slices define FILE".into()),
        };
        let items = (|| {
            let payload = serde_json::from_str(&read(Path::new(path))?)
                .map_err(|error| format!("{path}: {error}"))?;
            validate(&payload)
        })()
        .map_err(|error| format!("invalid writer slice: {error}"))?;
        if items.is_empty() {
            return Ok(Report::default());
        }
        define(&items, &mut open()?, owned.as_ref())
    })();
    match result {
        Ok(report) => {
            println!(
                "{}",
                serde_json::to_string(&report).expect("serializable slice report")
            );
            0
        }
        Err(error) => {
            eprintln!("slices define: {error}");
            2
        }
    }
}

#[cfg(test)]
#[path = "slices_tests.rs"]
mod tests;
