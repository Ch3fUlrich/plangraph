//! The batch's existing Keeper CLI and exact-tuple executable provider boundaries.
use pg_worker_core::{
    batch_steps::{CiClass, Claim, Classification, TrainJoin},
    run::record_io::atomic_write_private,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Grant {
    key: String,
    epoch: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum ClaimRecord {
    Held { grants: Vec<Grant> },
    Refused,
}

pub(super) struct Services {
    pub(super) repo: String,
    pub(super) batch: String,
    pub(super) base: String,
    pub(super) run_id: String,
    pub(super) repo_dir: PathBuf,
    pub(super) tool_path: String,
    pub(super) claim_path: PathBuf,
    pub(super) ci: PathBuf,
    pub(super) train: PathBuf,
    pub(super) adoption: Option<Vec<Grant>>,
}

fn key(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

fn provider_command(program: &Path, directory: &Path, tools: &str) -> Command {
    let mut command = Command::new(program);
    command
        .current_dir(directory)
        .env("PATH", tools)
        .env_remove("GH_REPO");
    command
}

fn invoke(
    command: Command,
    timeout: u64,
    input: Option<&Value>,
    label: &str,
) -> Result<(i32, Value), String> {
    let input = input.map(Value::to_string);
    let (code, bytes, _) =
        crate::adapter::run_command_input(command, Duration::from_secs(timeout), input.as_deref())
            .map_err(|error| format!("{label}: {}", error.into_error_data().message))?;
    if bytes.len() >= 4 * 1024 * 1024 {
        return Err(format!("{label}: response exceeds the record limit"));
    }
    let value = serde_json::from_slice(&bytes)
        .map_err(|_| format!("{label}: invalid JSON response (exit {code})"))?;
    Ok((code, value))
}

fn ordered_rows<'a>(answer: &'a Value, items: &[String]) -> Result<&'a [Value], String> {
    let rows = answer["results"]
        .as_array()
        .ok_or("Keeper response missing results")?;
    if rows.len() != items.len()
        || rows
            .iter()
            .zip(items)
            .any(|(row, item)| row["key"] != *item)
    {
        return Err("Keeper response does not match the ordered items".into());
    }
    Ok(rows)
}

fn current_lease(row: &Value) -> bool {
    row["lease_until"]
        .as_str()
        .and_then(|time| chrono::DateTime::parse_from_rfc3339(time).ok())
        .is_some_and(|until| until > chrono::Utc::now())
}

fn exact_fields(response: &Value, request: &Value, label: &str) -> Result<(), String> {
    for (field, value) in request.as_object().expect("typed request") {
        if response.get(field) != Some(value) {
            return Err(format!("{label}: response does not match {field}"));
        }
    }
    Ok(())
}

impl Services {
    fn command(&self, path: &Path) -> Command {
        provider_command(path, &self.repo_dir, &self.tool_path)
    }

    fn keeper(&self, verb: &str) -> Command {
        let mut command = self.command(Path::new("pg"));
        command
            .args([verb, "--json"])
            .env_remove("PG_IDEMPOTENCY_KEY")
            .env_remove("PG_EPOCH");
        command
    }

    fn read_claim(&self) -> Result<Option<ClaimRecord>, String> {
        use pg_spawnd::record_file::{read_json, ReadError};
        match read_json(&self.claim_path) {
            Ok(value) => serde_json::from_value(value)
                .map(Some)
                .map_err(|error| error.to_string()),
            Err(ReadError::Missing) => Ok(None),
            Err(ReadError::Invalid) => Err("invalid saved batch claim".into()),
        }
    }

    fn save_claim(&self, claim: &ClaimRecord) -> Result<(), String> {
        let bytes = serde_json::to_vec(claim).map_err(|error| error.to_string())?;
        atomic_write_private(&self.claim_path, &bytes).map_err(|error| error.to_string())
    }

    pub(super) fn claim(&self, items: &[String]) -> Result<Claim, String> {
        let grants = match self.read_claim()? {
            Some(ClaimRecord::Held { grants }) => grants,
            Some(ClaimRecord::Refused) => return Err("batch claim previously refused".into()),
            None => {
                let grants = match &self.adoption {
                    Some(grants) => {
                        self.verify(items, grants)?;
                        grants.clone()
                    }
                    None => self.claim_new(items)?,
                };
                self.save_claim(&ClaimRecord::Held {
                    grants: grants.clone(),
                })?;
                grants
            }
        };
        self.verify(items, &grants)?;
        let encoded = serde_json::to_string(&grants).map_err(|error| error.to_string())?;
        Ok(Claim {
            claim: key(&encoded),
        })
    }

    fn claim_new(&self, items: &[String]) -> Result<Vec<Grant>, String> {
        let mut command = self.keeper("claim-batch");
        command.args(items).env(
            "PG_IDEMPOTENCY_KEY",
            key(&format!("{}:claim:1", self.run_id)),
        );
        let (code, answer) = invoke(command, 120, None, "claim-batch")
            .map_err(|reason| format!("{reason}; claim outcome unknown, retaining request key"))?;
        if !matches!(code, 0 | 2) {
            return Err(format!("claim-batch: outcome unknown (exit {code})"));
        }
        let rows = ordered_rows(&answer, items)?;
        let mut grants = Vec::new();
        let mut refused = code != 0;
        for (row, item) in rows.iter().zip(items) {
            match (row["epoch"].as_u64(), row["error"].as_str()) {
                (Some(epoch), None) if epoch > 0 => {
                    if !current_lease(row)
                        || row["base_sha"].as_str().is_some_and(|sha| sha != self.base)
                    {
                        refused = true;
                    }
                    grants.push(Grant {
                        key: item.clone(),
                        epoch,
                    });
                }
                (None, Some(_)) => refused = true,
                _ => return Err("claim-batch: malformed reply, retain the same request key".into()),
            }
        }
        if refused {
            // The key remains stable until each acknowledged grant is released or no longer held.
            for grant in &grants {
                self.release(grant)?;
            }
            self.save_claim(&ClaimRecord::Refused)?;
            return Err("claim-batch refused at least one item or granted another base".into());
        }
        Ok(grants)
    }

    fn release(&self, grant: &Grant) -> Result<(), String> {
        let mut command = self.keeper("release");
        command
            .arg(&grant.key)
            .env("PG_EPOCH", grant.epoch.to_string());
        if invoke(command, 120, None, "release").is_ok_and(|(code, _)| code == 0) {
            return Ok(());
        }
        let mut show = self.keeper("show");
        show.arg(&grant.key);
        let (code, item) = invoke(show, 120, None, "show live claim")?;
        if code == 0
            && item["key"] == grant.key
            && item["epoch"].as_u64().is_some_and(|epoch| {
                epoch != grant.epoch
                    || item["state"]
                        .as_str()
                        .is_some_and(|state| state != "claimed")
            })
        {
            Ok(())
        } else {
            Err("claim release could not be confirmed".into())
        }
    }

    pub(super) fn renew(&self, items: &[String], claim: &Claim) -> Result<(), String> {
        let Some(ClaimRecord::Held { grants }) = self.read_claim()? else {
            return Err("saved batch claim unavailable".into());
        };
        let encoded = serde_json::to_string(&grants).map_err(|error| error.to_string())?;
        if claim.claim != key(&encoded) {
            return Err("saved epoch receipt differs from the batch claim".into());
        }
        self.verify(items, &grants)
    }

    fn verify(&self, items: &[String], grants: &[Grant]) -> Result<(), String> {
        if grants.len() != items.len()
            || grants
                .iter()
                .zip(items)
                .any(|(grant, item)| grant.key != *item || grant.epoch == 0)
        {
            return Err("saved claims do not match the ordered batch items".into());
        }
        let mut command = self.keeper("heartbeat-batch");
        for grant in grants {
            command.args(["--claim", &grant.key, &grant.epoch.to_string()]);
        }
        let (code, answer) = invoke(command, 120, None, "heartbeat-batch")?;
        if code != 0
            || ordered_rows(&answer, items)?
                .iter()
                .zip(grants)
                .any(|(row, grant)| row["epoch"] != grant.epoch || !current_lease(row))
        {
            return Err("Keeper did not renew every saved epoch".into());
        }
        Ok(())
    }

    pub(super) fn ci_class(&self, head: &str, pr: u64) -> Result<CiClass, String> {
        let request = json!({"repo":self.repo,"head":head,"pr":pr});
        let (code, response) = invoke(
            self.command(&self.ci),
            1800,
            Some(&request),
            "CI classifier",
        )
        .map_err(|error| {
            if error.strip_prefix("CI classifier: ") == Some(crate::adapter::COMMAND_TIMEOUT) {
                "ci_pending: CI classifier did not settle before its read deadline".into()
            } else {
                error
            }
        })?;
        if code != 0 {
            return Err(format!("CI classifier refused (exit {code})"));
        }
        if matches!(
            response["status"].as_str(),
            Some("pending" | "queued" | "in_progress")
        ) {
            exact_fields(&response, &request, "CI classifier")?;
            return Err("ci_pending: the exact-head workflow is still running".into());
        }
        exact_fields(&response, &request, "CI classifier")?;
        let result: CiClass = serde_json::from_value(json!({
            "classification": response["classification"], "run": response["run"], "attempt": response["attempt"],
        })).map_err(|_| "CI classifier did not return completed classification evidence")?;
        if result.run == 0 || result.attempt == 0 {
            return Err("CI classifier returned a zero run or attempt".into());
        }
        Ok(result)
    }

    pub(super) fn train_join(
        &self,
        head: &str,
        pr: u64,
        ci: &CiClass,
    ) -> Result<TrainJoin, String> {
        if !matches!(ci.classification, Classification::Green) {
            return Err("train join requires the recorded green CI attempt".into());
        }
        let request = json!({"repo":self.repo,"batch_key":self.batch,"head":head,"pr":pr,"run":ci.run,"attempt":ci.attempt});
        let mut command = self.command(&self.train);
        command.env("PG_IDEMPOTENCY_KEY", key(&request.to_string()));
        let (code, response) = invoke(command, 120, Some(&request), "train join")?;
        if code != 0 {
            return Err(format!("train join refused (exit {code})"));
        }
        exact_fields(&response, &request, "train join")?;
        let output: TrainJoin = serde_json::from_value(
            json!({"train":response["train"],"manifest":response["manifest"]}),
        )
        .map_err(|_| "train join missing manifest evidence")?;
        if output.train.trim().is_empty() || output.manifest.trim().is_empty() {
            return Err("train join missing manifest evidence".into());
        }
        Ok(output)
    }
}

#[cfg(test)]
#[path = "native_batch_services_tests.rs"]
mod tests;
