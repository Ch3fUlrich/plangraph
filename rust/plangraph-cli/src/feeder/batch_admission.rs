//! Shared admission policy for explicit writer batch rosters.
use super::{adapters::Keeper, selection, specs, Env, Task, Transport};
use pg_worker_core::run::record::{normalize_item_key, valid_item_key};
use serde_json::Value;
use std::{collections::BTreeSet, io::Read, path::Path};

pub(super) const MIN_ITEMS: usize = 5;
pub(super) const MAX_ITEMS: usize = 20;
const USAGE: &str = "usage: plangraph batch admit [--repo PATH] (spawn card on stdin)";

/// Validate and count distinct items before consulting Keeper for a short-batch exception.
fn check(
    card: &Value,
    related: impl FnOnce(&BTreeSet<String>) -> Result<bool, String>,
) -> Result<(), String> {
    let keys: BTreeSet<_> = card["item_keys"]
        .as_array()
        .ok_or("batch card needs item_keys")?
        .iter()
        .map(|value| {
            value
                .as_str()
                .filter(|key| valid_item_key(key))
                .map(normalize_item_key)
                .ok_or("batch item_keys must contain only qualified item keys")
        })
        .collect::<Result<_, _>>()?;
    let count = keys.len();
    let reason = card["batch_reason"].as_str().unwrap_or_default().trim();
    if (MIN_ITEMS..=MAX_ITEMS).contains(&count)
        || (0 < count
            && count < MIN_ITEMS
            && (reason
                .strip_prefix("fix-round:")
                .is_some_and(|detail| !detail.trim().is_empty())
                || (reason == "no-related-ready-item" && !related(&keys)?)))
    {
        return Ok(());
    }
    Err(format!(
        "batch_size: {count} items, {MIN_ITEMS} to {MAX_ITEMS} required"
    ))
}

/// Read authoritative roster members, then use feeder scope matching on eligible Keeper rows.
fn related_ready(
    keeper: &impl Transport,
    repo: &Path,
    keys: &BTreeSet<String>,
) -> Result<bool, String> {
    let project = keys
        .first()
        .and_then(|key| key.split_once(':'))
        .ok_or("empty batch")?
        .0;
    if keys
        .iter()
        .any(|key| key.split_once(':').map(|pair| pair.0) != Some(project))
    {
        return Err("batch_size: no-related-ready-item requires one Keeper project".into());
    }
    let ready = super::form::ready_for_project(keeper, project)?;
    let snapshot = keeper.call("snapshot?fmt=json", None)?;
    let rows = snapshot["items"]
        .as_array()
        .ok_or("Keeper snapshot missing items")?;
    let scope = |mut task: Task| -> Result<Task, String> {
        if let Some(files) = specs::write_set(repo, &task.key)? {
            task.files = files;
        }
        Ok(task)
    };
    let batch = keys
        .iter()
        .map(|key| {
            let row = rows
                .iter()
                .find(|row| row["key"].as_str() == Some(key.as_str()))
                .ok_or_else(|| format!("Keeper snapshot missing {key}"))?;
            scope(selection::decode_task(row)?)
        })
        .collect::<Result<Vec<_>, String>>()?;
    selection::validate_ready(&ready)?;
    for row in ready["items"].as_array().expect("validated ready items") {
        selection::decode_task(row)?;
    }
    for item in selection::eligible(&ready, &[]).expect("validated ready response") {
        if !keys.contains(item.key.as_str()) && selection::related(&scope(item)?, &batch) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Validate the spawn card from stdin and return a refusal before placement.
pub fn run(env: &Env, args: &[String]) -> i32 {
    let result = (|| {
        let repo = match args {
            [] => Path::new("."),
            [flag, path] if flag == "--repo" => Path::new(path),
            _ => return Err(USAGE.into()),
        };
        let mut input = Vec::new();
        const MAX_CARD_BYTES: u64 = 256 * 1024;
        std::io::stdin()
            .take(MAX_CARD_BYTES + 1)
            .read_to_end(&mut input)
            .map_err(|_| "cannot read batch card")?;
        if input.len() as u64 > MAX_CARD_BYTES {
            return Err("batch card exceeds size limit".into());
        }
        let card: Value = serde_json::from_slice(&input).map_err(|_| "invalid batch card JSON")?;
        check(&card, |keys| {
            related_ready(&Keeper { env }, repo, keys)
                .map_err(|error| format!("batch_size: cannot verify related ready items: {error}"))
        })
    })();
    match result {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("{error}");
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct KeeperFixture(Value);

    /// Aliases for the same item cannot fill an undersized batch.
    #[test]
    fn count_uses_canonical_item_keys() {
        let card = json!({"item_keys":["demo:A","demo:demo:A","demo:B","demo:C","demo:D"]});
        assert_eq!(
            check(&card, |_| unreachable!("no Keeper exception requested")),
            Err("batch_size: 4 items, 5 to 20 required".into())
        );
    }

    impl Transport for KeeperFixture {
        fn call(&self, verb: &str, _: Option<Value>) -> Result<Value, String> {
            match verb {
                "ready?fmt=json&all=1&agent=1&project=demo" => Ok(self.0.clone()),
                "snapshot?fmt=json" => {
                    Ok(json!({"items":[{"key":"demo:BATCH-0","files":["src/lib.rs"]}]}))
                }
                _ => Err("unexpected Keeper query".into()),
            }
        }
    }

    /// Check both key area and shared paths, including an empty ready inventory.
    #[test]
    fn short_batch_exception_requires_no_related_ready_item() {
        let repo = tempfile::tempdir().unwrap();
        let card = json!({"item_keys":["demo:BATCH-0"],"batch_reason":"no-related-ready-item"});
        for row in [
            json!({"key":"demo:BATCH-1"}),
            json!({"key":"demo:OTHER-1","files":["src/lib.rs"]}),
        ] {
            let keeper = KeeperFixture(json!({"items":[row]}));
            assert_eq!(
                check(&card, |keys| related_ready(&keeper, repo.path(), keys)),
                Err("batch_size: 1 items, 5 to 20 required".into())
            );
        }
        let keeper = KeeperFixture(json!({"items":[]}));
        assert!(check(&card, |keys| related_ready(&keeper, repo.path(), keys)).is_ok());
    }

    #[test]
    fn merged_work_cannot_supply_a_related_ready_item() {
        let repo = tempfile::tempdir().unwrap();
        let keeper = KeeperFixture(json!({"items":[
            {"key":"demo:BATCH-1","merged_on_default":true}
        ]}));
        let keys = BTreeSet::from(["demo:BATCH-0".to_owned()]);
        assert!(!related_ready(&keeper, repo.path(), &keys).unwrap());
    }
}
