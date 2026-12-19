//! Private input binding and in-flight intent for the existing batch step list.
use super::{Admitted, Args};
use crate::{
    record_file::{open_record, MAX_RECORD_BYTES},
    step_runner::{step_name, Inputs, Limits, Runner, StageSink, StepActions},
    step_runner_log::StepLog,
};
use pg_worker_core::{
    batch_steps::{BatchSteps, ResultOf, Step, StepAttempt},
    run::record_io::atomic_write_private,
};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
};

const INPUTS: &str = "batch-steps-inputs.json";
const INTENT: &str = "batch-steps-intent.json";

#[derive(Deserialize, PartialEq, Eq, Serialize)]
pub(super) struct Files {
    repo: PathBuf,
    request: PathBuf,
    request_sha256: String,
    steps: PathBuf,
    brief: PathBuf,
    brief_sha256: String,
    ci_class_command: PathBuf,
    train_join_command: PathBuf,
}

#[derive(Deserialize, PartialEq, Eq, Serialize)]
struct Binding {
    files: Files,
    batch_key: String,
    repo_slug: String,
    origin: String,
    run_id: String,
    host: String,
    lane: String,
    items: Vec<String>,
    base: String,
    worktree: PathBuf,
}

#[derive(Deserialize, Serialize)]
struct Checkpoint<I> {
    #[serde(flatten)]
    inputs: I,
    steps_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    previous_review_prefix_sha256: Option<String>,
}

fn canonical(path: &Path, kind: &str) -> Result<PathBuf, String> {
    path.canonicalize()
        .map_err(|error| format!("{kind} {}: {error}", path.display()))
}

fn read(path: &Path) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    open_record(path)?
        .take(MAX_RECORD_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_RECORD_BYTES {
        return Err(io::Error::other("file exceeds the record size limit"));
    }
    Ok(bytes)
}

fn read_optional(path: &Path, kind: &str) -> Result<Option<Vec<u8>>, String> {
    match read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("{kind} {}: {error}", path.display())),
    }
}

fn decode<T: DeserializeOwned>(bytes: &[u8], path: &Path, kind: &str) -> Result<T, String> {
    serde_json::from_slice(bytes).map_err(|error| format!("{kind} {}: {error}", path.display()))
}

fn read_json<T: DeserializeOwned>(path: &Path, kind: &str) -> Result<Option<T>, String> {
    read_optional(path, kind)?
        .map(|bytes| decode(&bytes, path, kind))
        .transpose()
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn save(path: &Path, value: &impl Serialize, kind: &str) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|error| error.to_string())?;
    atomic_write_private(path, &bytes)
        .map_err(|error| format!("{kind} {}: {error}", path.display()))
}

fn provider_path(path: &Path) -> Result<PathBuf, String> {
    match path.canonicalize() {
        Ok(path) => Ok(path),
        // A terminal replay may be reported after a provider was decommissioned.
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(path.into()),
        Err(error) => Err(format!("provider {}: {error}", path.display())),
    }
}

fn executable(path: &Path) -> Result<(), String> {
    let metadata =
        fs::metadata(path).map_err(|error| format!("provider {}: {error}", path.display()))?;
    #[cfg(unix)]
    let has_execute_bit = {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    };
    #[cfg(not(unix))]
    let has_execute_bit = true;
    if !metadata.is_file() || !has_execute_bit {
        return Err(format!(
            "provider {} is not an executable file",
            path.display()
        ));
    }
    Ok(())
}

impl Files {
    pub(super) fn open(args: &Args) -> Result<Self, String> {
        let repo = canonical(&args.repo, "repo")?;
        if repo != args.repo || !repo.is_dir() {
            return Err("--repo must name the canonical repository directory".into());
        }
        let request = canonical(&args.request, "request")?;
        let run_dir = request
            .parent()
            .ok_or("request needs a private run directory")?;
        let steps_dir = args.steps.parent().ok_or("steps file needs a directory")?;
        let name = args
            .steps
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or("invalid steps filename")?;
        if request.file_name().and_then(|name| name.to_str()) != Some("native-request.json")
            || canonical(steps_dir, "steps directory")? != run_dir
        {
            return Err("request and steps file must be in the same private run directory".into());
        }
        if name.ends_with(".lock")
            || [
                INPUTS,
                INTENT,
                "record.json",
                "native-request.json",
                "receipt.json",
                "launch-receipt.json",
                "landing-stop.json",
                "batch-steps-claim.json",
                "native.log",
                "native.last",
                "ledger.jsonl",
                "ledger.lock",
                "reviews",
                "worktree",
            ]
            .contains(&name)
        {
            return Err("steps filename is reserved for native run state".into());
        }
        let steps = run_dir.join(name);
        let brief = canonical(&args.brief, "brief")?;
        let request_bytes = read(&request).map_err(|error| format!("request: {error}"))?;
        let payload: serde_json::Value = serde_json::from_slice(&request_bytes)
            .map_err(|error| format!("request JSON: {error}"))?;
        let brief_bytes = read(&brief).map_err(|error| format!("brief: {error}"))?;
        if payload["prompt"].as_str().map(str::as_bytes) != Some(brief_bytes.as_slice()) {
            return Err("brief bytes differ from the native request prompt".into());
        }
        Ok(Self {
            repo,
            request,
            request_sha256: digest(&request_bytes),
            steps,
            brief,
            brief_sha256: digest(&brief_bytes),
            ci_class_command: provider_path(&args.ci_class_command)?,
            train_join_command: provider_path(&args.train_join_command)?,
        })
    }

    pub(super) fn open_runner(
        self,
        args: &Args,
        admitted: &Admitted,
        limits: Limits,
        actions: &mut dyn StepActions,
        clock: &mut dyn FnMut() -> i64,
    ) -> Result<(Runner, BatchSink, bool), String> {
        if admitted.base != args.base {
            return Err("requested base differs from the admitted base".into());
        }
        if admitted.items != args.items {
            return Err("ordered item keys differ from the admitted card".into());
        }
        let run_dir = self.request.parent().expect("validated run directory");
        if run_dir.file_name().and_then(|name| name.to_str()) != Some(admitted.run_id.as_str()) {
            return Err("request directory differs from the admitted run ID".into());
        }
        let binding_path = run_dir.join(INPUTS);
        let intent_path = run_dir.join(INTENT);
        let binding = Binding {
            files: self,
            batch_key: args.batch_key.clone(),
            repo_slug: admitted.repo_slug.to_ascii_lowercase(),
            origin: admitted.origin.clone(),
            run_id: admitted.run_id.clone(),
            host: admitted.host.clone(),
            lane: admitted.lane.clone(),
            items: args.items.clone(),
            base: args.base.clone(),
            worktree: admitted.worktree.clone(),
        };
        let inputs = Inputs {
            repo: binding.repo_slug.clone(),
            batch_key: args.batch_key.clone(),
            items: args.items.clone(),
            base: args.base.clone(),
            brief: binding
                .files
                .brief
                .to_str()
                .ok_or("brief path is not UTF-8")?
                .into(),
        };
        let log = StepLog {
            path: binding.files.steps.clone(),
            journal_repo: admitted.journal.then(|| inputs.repo.clone()),
            item_keys: inputs.items.clone(),
            base: inputs.base.clone(),
        };
        let saved = read_optional(&log.path, "steps file")?;
        let previous = read_json::<Checkpoint<Binding>>(&binding_path, "saved batch inputs")?;
        let intent = read_json::<Intent>(&intent_path, "step intent")?;
        let mut sink = BatchSink {
            log,
            binding_path,
            intent_path,
            binding,
            prefix: String::new(),
        };
        let mut recovered = false;
        let runner = match (previous, saved) {
            (None, None) if intent.is_none() => {
                executable(&sink.binding.files.ci_class_command)?;
                executable(&sink.binding.files.train_join_command)?;
                let runner = Runner::new(inputs, limits);
                sink.record_checkpoint(runner.steps())?;
                runner
            }
            (Some(previous), Some(saved)) => {
                if previous.inputs != sink.binding {
                    return Err(format!(
                        "saved batch inputs differ from this invocation ({})",
                        sink.binding_path.display()
                    ));
                }
                let path = &sink.log.path;
                let saved_digest = digest(&saved);
                let interrupted_deferred_write = previous.previous_review_prefix_sha256.as_deref()
                    == Some(saved_digest.as_str())
                    && intent.as_ref().is_some_and(|intent| {
                        intent.step == "review"
                            && (intent.prior.is_empty() || intent.prior == saved_digest)
                    });
                let steps = if let Some(intent) =
                    intent.as_ref().filter(|intent| intent.candidate.is_some())
                {
                    intent.recover_checkpoint(&previous.steps_sha256, &saved, path)?
                } else if previous.steps_sha256 != saved_digest && !interrupted_deferred_write {
                    return Err(format!(
                        "steps file digest differs from the saved batch inputs: {}",
                        path.display()
                    ));
                } else {
                    decode(&saved, path, "steps file")?
                };
                sink.prefix =
                    digest(&serde_json::to_vec_pretty(&steps).map_err(|error| error.to_string())?);
                let mut runner = Runner::resume(inputs, limits, steps)
                    .map_err(|error| format!("steps file {}: {error}", path.display()))?;
                verify_worktree(runner.steps(), &sink.binding.worktree)?;
                if let Some(intent) = intent {
                    let settled = intent_matches_last(&intent, runner.steps());
                    if !settled
                        && intent.step == "review"
                        && (intent.prior.is_empty() || intent.prior == sink.prefix)
                        && runner.recover_review(
                            actions,
                            intent.step_index,
                            intent.attempt,
                            clock(),
                        )?
                    {
                        sink.record(runner.steps())?;
                        recovered = true;
                    } else if interrupted_deferred_write {
                        return Err(
                            "interrupted deferred review has no verified native result".into()
                        );
                    } else if intent.step != "push" || intent.prior != sink.prefix {
                        recovered = settled
                            && intent.step == "review"
                            && runner.deferred_outcome().is_some();
                        settle_intent(&sink.intent_path, &intent, runner.steps())?;
                    }
                }
                runner
            }
            (Some(_), None) => {
                return Err(format!(
                    "bound steps file is missing: {}",
                    sink.log.path.display()
                ))
            }
            _ => {
                return Err(format!(
                    "unbound steps file or intent for {}",
                    sink.log.path.display()
                ))
            }
        };
        Ok((runner, sink, recovered))
    }
}

fn verify_worktree(steps: &BatchSteps, expected: &Path) -> Result<(), String> {
    for row in &steps.rows {
        if let Step::Worktree {
            result: ResultOf::Completed { output },
            ..
        } = &row.step
        {
            if Path::new(&output.worktree) != expected {
                return Err("recorded worktree differs from the admitted worktree".into());
            }
        }
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
struct Intent {
    step: String,
    step_index: usize,
    attempt: u32,
    #[serde(default)]
    prior: String,
    #[serde(default)]
    publication: Option<Value>,
    #[serde(default)]
    candidate: Option<Candidate>,
}

#[derive(Serialize, Deserialize)]
struct Candidate {
    row: StepAttempt,
    digest: String,
}

impl Intent {
    /// Roll back only the in-memory view of a split push checkpoint before rechecking its effect.
    fn recover_checkpoint(
        &self,
        bound: &str,
        bytes: &[u8],
        path: &Path,
    ) -> Result<BatchSteps, String> {
        let candidate = self.candidate.as_ref().expect("candidate checked");
        if self.step != "push"
            || self.publication.is_none()
            || !self.matches(&candidate.row)
            || !matches!(
                candidate.row.step,
                Step::Push {
                    result: ResultOf::Completed { .. },
                    ..
                }
            )
            || (bound != self.prior && bound != candidate.digest)
        {
            return Err("split push checkpoint does not match the saved intent".into());
        }
        let sha = digest(bytes);
        let mut steps: BatchSteps = decode(bytes, path, "steps file")?;
        if sha == candidate.digest {
            let last = steps.rows.pop().ok_or("missing push candidate row")?;
            if serde_json::to_value(&last).ok() != serde_json::to_value(&candidate.row).ok() {
                return Err("split push checkpoint contains another candidate".into());
            }
        } else if sha != self.prior {
            return Err("split push checkpoint contains another prefix".into());
        }
        let prefix = serde_json::to_vec_pretty(&steps).map_err(|error| error.to_string())?;
        if digest(&prefix) != self.prior {
            return Err("split push checkpoint prefix differs from the intent".into());
        }
        Ok(steps)
    }

    /// Check that a published row belongs to this exact in-flight attempt.
    fn matches(&self, row: &StepAttempt) -> bool {
        step_name(&row.step) == self.step
            && row.stage.step_index == self.step_index
            && row.stage.attempt == self.attempt
    }
}

fn needs_intent(step: &str) -> bool {
    matches!(step, "worktree" | "write" | "review" | "fix" | "push")
}

fn remove_intent(path: &Path) -> Result<(), String> {
    fs::remove_file(path).map_err(|error| format!("clear step intent {}: {error}", path.display()))
}

fn settle_intent(path: &Path, intent: &Intent, steps: &BatchSteps) -> Result<(), String> {
    if intent_matches_last(intent, steps) {
        return remove_intent(path);
    }
    Err(format!(
        "uncertain {} at step {} attempt {}; retained intent {}",
        intent.step,
        intent.step_index,
        intent.attempt,
        path.display()
    ))
}

/// An intent can refer only to the last published row.
fn intent_matches_last(intent: &Intent, steps: &BatchSteps) -> bool {
    steps.rows.last().is_some_and(|row| {
        needs_intent(&intent.step)
            && step_name(&row.step) == intent.step
            && row.stage.step_index == intent.step_index
            && row.stage.attempt == intent.attempt
    })
}

pub(super) struct BatchSink {
    pub(super) log: StepLog,
    binding_path: PathBuf,
    intent_path: PathBuf,
    binding: Binding,
    prefix: String,
}

impl BatchSink {
    fn record_checkpoint(&mut self, steps: &BatchSteps) -> Result<(), String> {
        let mut next = String::new();
        let previous_review_prefix_sha256 = if steps
            .rows
            .last()
            .is_some_and(|row| row.step.review_deferral().is_some())
        {
            read_optional(&self.log.path, "steps file")?.map(|bytes| digest(&bytes))
        } else {
            None
        };
        self.log.record_bound(steps, |bytes| {
            if bytes.len() as u64 > MAX_RECORD_BYTES {
                return Err("steps file exceeds the record size limit".into());
            }
            next = digest(bytes);
            if let Some(row) = steps.rows.last().filter(|row| {
                matches!(
                    row.step,
                    Step::Push {
                        result: ResultOf::Completed { .. },
                        ..
                    }
                )
            }) {
                if let Some(mut intent) = read_json::<Intent>(&self.intent_path, "step intent")? {
                    if intent.matches(row)
                        && intent.prior == self.prefix
                        && intent.publication.is_some()
                    {
                        intent.candidate = Some(Candidate {
                            row: serde_json::from_value(
                                serde_json::to_value(row).map_err(|error| error.to_string())?,
                            )
                            .map_err(|error| error.to_string())?,
                            digest: next.clone(),
                        });
                        save(
                            &self.intent_path,
                            &intent,
                            "push checkpoint candidate not saved",
                        )?;
                    }
                }
            }
            let checkpoint = Checkpoint {
                inputs: &self.binding,
                steps_sha256: next.clone(),
                previous_review_prefix_sha256,
            };
            save(&self.binding_path, &checkpoint, "batch inputs not saved")
        })?;
        self.prefix = next;
        Ok(())
    }
}

impl StageSink for BatchSink {
    fn before_attempt(
        &mut self,
        step: &str,
        step_index: usize,
        attempt: u32,
    ) -> Result<(), String> {
        if needs_intent(step) {
            if let Some(intent) = read_json::<Intent>(&self.intent_path, "step intent")? {
                return if step == "push"
                    && intent.step == step
                    && intent.prior == self.prefix
                    && intent.step_index == step_index
                    && intent.attempt == attempt
                {
                    Ok(())
                } else {
                    Err("unmatched saved step intent".into())
                };
            }
            save(
                &self.intent_path,
                &Intent {
                    step: step.into(),
                    step_index,
                    attempt,
                    prior: self.prefix.clone(),
                    publication: None,
                    candidate: None,
                },
                "step intent not saved",
            )?;
        }
        Ok(())
    }

    fn publication(&mut self, updated: Option<&Value>) -> Result<Option<Value>, String> {
        let mut intent: Intent =
            read_json(&self.intent_path, "step intent")?.ok_or("missing batch push intent")?;
        if intent.step != "push" || intent.prior != self.prefix {
            return Err("batch push intent differs from the bound checkpoint".into());
        }
        if let Some(updated) = updated {
            if intent.candidate.is_some() {
                return Err("saved push candidate requires remote verification".into());
            }
            intent.publication = Some(updated.clone());
            save(&self.intent_path, &intent, "push intent not saved")?;
        }
        Ok(intent.publication)
    }

    fn settle_row(&mut self, row: StepAttempt) -> Result<StepAttempt, String> {
        if !matches!(row.step, Step::Push { .. }) {
            return Ok(row);
        }
        let intent: Intent =
            read_json(&self.intent_path, "step intent")?.ok_or("missing push intent")?;
        let Some(candidate) = intent.candidate.as_ref() else {
            return Ok(row);
        };
        if !intent.matches(&row)
            || serde_json::to_value(&candidate.row.step).ok()
                != serde_json::to_value(&row.step).ok()
        {
            return Err("verified publication disagrees with its saved candidate row".into());
        }
        serde_json::from_value(
            serde_json::to_value(&candidate.row).map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())
    }

    fn record(&mut self, steps: &BatchSteps) -> Result<(), String> {
        self.record_checkpoint(steps)?;
        if steps
            .rows
            .last()
            .is_some_and(|row| needs_intent(step_name(&row.step)))
        {
            remove_intent(&self.intent_path)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(root: &Path, run: &Path, name: &str) -> Args {
        Args {
            repo: fs::canonicalize(root.join("repo")).unwrap(),
            batch_key: "fixture".into(),
            items: vec!["demo:ONE".into()],
            base: "1".repeat(40),
            brief: root.join("brief.md"),
            steps: run.join(name),
            request: run.join("native-request.json"),
            ci_class_command: root.join("ci"),
            train_join_command: root.join("train"),
        }
    }

    #[test]
    fn steps_files_cannot_replace_any_run_directory_artifact() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let run = root.join("run-fixture");
        fs::create_dir_all(&run).unwrap();
        fs::create_dir(root.join("repo")).unwrap();
        fs::write(root.join("brief.md"), "brief\n").unwrap();
        fs::write(
            run.join("native-request.json"),
            serde_json::json!({"prompt":"brief\n"}).to_string(),
        )
        .unwrap();
        for name in [
            "native.log",
            "native.last",
            "ledger.jsonl",
            "ledger.lock",
            "reviews",
            "worktree",
        ] {
            let error = Files::open(&args(root, &run, name))
                .err()
                .unwrap_or_else(|| panic!("reserved name {name} accepted"));
            assert!(error.contains("reserved"), "{name}: {error}");
        }
        assert!(Files::open(&args(root, &run, "steps.json")).is_ok());
    }
}
