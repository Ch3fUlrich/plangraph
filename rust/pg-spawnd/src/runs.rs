//! Local runs; review quota fallthrough is supported; writer checks/continuation, delivery,
//! dispatch refusal and D3622 liveness remain unported; packs/env use Python.
use crate::{errors::ToolError, placement::Args};
use pg_worker_core::run::{
    record::{new_job_id, new_run_id, RunRecord, Status},
    slot_bind::BindError,
    supervise::{RunSpec, StartError},
    supervisor::{Supervisor, SupervisorError},
};
use serde_json::{json, Value};
#[cfg(test)]
#[path = "runs_claim_tests.rs"]
mod claim_tests;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

pub(crate) struct Runs {
    pub supervisor: Arc<Supervisor>,
    pub jobs: Arc<Mutex<BTreeMap<String, String>>>,
}
impl Runs {
    pub fn new(supervisor: Arc<Supervisor>) -> Self {
        Self {
            supervisor,
            jobs: Arc::new(Mutex::new(BTreeMap::new())),
        }
    }
    pub fn spawn(
        &self,
        state: &Path,
        args: &Args,
        host: &str,
        role: Value,
        plan: Value,
    ) -> Result<Value, ToolError> {
        self.spawn_using(state, args, host, role, plan, |state, request| {
            // Each Codex writer probe has its own deadline and host retries can back off.
            let timeout = if request["role"] == "implement" && request["leg"]["harness"] == "codex"
            {
                Duration::from_secs(1500)
            } else {
                Duration::from_secs(30)
            };
            crate::launch::LaunchAdapter::from_env().request_for_launch(state, request, timeout)
        })
    }
    fn spawn_using(
        &self,
        state: &Path,
        args: &Args,
        host: &str,
        role: Value,
        plan: Value,
        mut launch_adapter: impl FnMut(
            &Path,
            &mut Value,
        ) -> Result<crate::launch::LaunchSpec, ToolError>,
    ) -> Result<Value, ToolError> {
        crate::lab::guard_prompt(args)?;
        let (run_id, job_id) = (new_run_id(), new_job_id());
        let admission = match crate::round_progress::admit(state, args) {
            Ok(admission) => admission,
            Err(error) => return crate::round_progress::record_refusal(state, host, args, error),
        };
        let dry = args.get("dry_run") == Some(&json!(true));
        let cwd =
            std::env::current_dir().map_err(|_| internal("could not read current directory"))?;
        let leg = plan["first_leg"].clone();
        let shadow = args["card"]["review_shadow_for"]
            .as_str()
            .filter(|_| role == "review");
        let cwd = if let Some(head) = shadow {
            let checkout = args["card"]["review_checkout"]
                .as_str()
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .ok_or_else(|| internal("review comparison checkout missing"))?;
            if crate::cli_review::git(&checkout, &["rev-parse", "HEAD"])? != head {
                return Err(internal("review comparison checkout moved"));
            }
            checkout
        } else if role == "review"
            && (crate::cli_review::eligible(&leg) || args.get("seats") == Some(&json!(true)))
        {
            crate::cli_review::cwd(args, cwd)?
        } else if crate::muse::is_muse(&leg) {
            muse_writer_checkout(args, cwd)
        } else {
            cwd
        };
        let mut launch_req = json!({
            "run_id":run_id,"job_id":job_id,"role":role,"dry_run":dry,"leg":leg,
            "writer_families":args.get("writer_families").cloned().unwrap_or(json!([])),
            "review_of":args.get("review_of"),
            "prompt":args["prompt"],"card":args["card"],"cwd":cwd.to_string_lossy(),"state":state.to_string_lossy()
        });
        let mut launch = launch_adapter(state, &mut launch_req)?;
        if role == "review" && shadow.is_none() {
            if let Some(scopes) = crate::review_part_scope::plan(args, &leg, &launch)? {
                drop(admission);
                return crate::review_part_executor::run(
                    self,
                    state,
                    args,
                    host,
                    &role,
                    &plan,
                    &leg,
                    &cwd,
                    dry,
                    &scopes,
                    &mut launch_adapter,
                );
            }
        }
        let review = crate::prompt::prepare_launch(args, &leg, &mut launch, dry)?;
        crate::launch::verify_review_head(&launch_req, review.as_ref())?;
        let mut args = args.clone();
        args.insert(
            "writer_families".into(),
            launch_req["writer_families"].clone(),
        );
        let started = self.start_prepared(
            state,
            &args,
            host,
            &role,
            &plan,
            &leg,
            &run_id,
            &job_id,
            launch,
            review.as_ref(),
            &admission.fields,
            dry,
            None,
        )?;
        drop(admission);
        if started["status"] == "refused" {
            return Ok(started);
        }
        let timeout = wait_duration(args.get("wait_seconds"));
        if args.get("wait_seconds").is_none() {
            return wait_until(state, &run_id, |record, elapsed| {
                record["first_heartbeat_at"].is_number() || elapsed >= Duration::from_secs(5)
            });
        }
        if role == "review" || timeout.is_zero() {
            return wait(state, &run_id, timeout);
        }
        // The supervisor saves a queued run before its worker takes a slot.
        crate::run_owner_client::wait(state, &run_id, false, Some(timeout))
    }

    /// Supervise an admitted local launch using the final checkout and resolved environment.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn start_prepared(
        &self,
        state: &Path,
        args: &Args,
        host: &str,
        role: &Value,
        plan: &Value,
        leg: &Value,
        run_id: &str,
        job_id: &str,
        mut launch: crate::launch::LaunchSpec,
        review: Option<&crate::cli_review::Dispatch>,
        admission_fields: &Value,
        dry: bool,
        part: Option<&crate::review_part_scope::PartDispatch<'_>>,
    ) -> Result<Value, ToolError> {
        let lab = crate::lab::Lab::load_or_warn();
        if lab.enabled {
            let repos = crate::prompt::repos();
            let repo = args
                .get("card")
                .and_then(|card| crate::lab::repo(card, &repos));
            crate::lab::guard_leg(&lab, repo, leg)?;
        }
        let planner_output = if role == "orchestrate" || role == "research" {
            crate::native_writer_host::outputs::planner_output(
                args["prompt"].as_str().unwrap_or_default(),
                &launch.cwd,
            )
            .map_err(crate::placement::parameter)?
        } else {
            None
        };
        // The id is claimed before the prompt, the captured config or any record is written
        // into its directory: a refused id leaves every existing run of that id untouched.
        if !dry {
            self.supervisor
                .claim_run(run_id)
                .map_err(|error| match error {
                    SupervisorError::Start(StartError::Admission(BindError::Exists)) => {
                        internal("run id already started or claimed")
                    }
                    SupervisorError::Start(StartError::Admission(cause)) => {
                        internal(&cause.to_string())
                    }
                    other => internal(&other.to_string()),
                })?;
        }
        let mut base = json!({"card_hash":crate::pyjson::card_hash(&args["card"]),"role":role,
            "plan":plan,"chosen_leg":null,"request_side_model":null,"witness_kind":null,
            "writer_family":leg["family"],"cwd":launch.cwd.to_string_lossy(),"job_id":job_id});
        if let Some(decision) = args["card"]["effort_decision"].as_str().filter(|decision| {
            role != "review" && pg_worker_core::review_run::valid_decision(decision)
        }) {
            base["effort_decision"] = json!(decision);
        }
        if let Some(path) = planner_output {
            if !dry {
                std::fs::create_dir_all(&path)
                    .map_err(|error| internal(&format!("output_directory: {error}")))?;
                launch.env.insert(
                    "PLANGRAPH_OUTPUT_DIR".into(),
                    path.to_string_lossy().into_owned(),
                );
            }
            base["output_dir"] = json!(path);
        }
        if let Some(project) = crate::memory_legs::applies_configured(args, leg) {
            base[crate::memory_legs::RECORD_PROJECT] = json!(project);
        }
        // The reservation this seat was admitted under (seat_admission), so the slot is not counted twice.
        if let Some(token) = args.get(crate::seat_admission::TOKEN_FIELD) {
            base[crate::seat_admission::TOKEN_FIELD] = token.clone();
        }
        if let Some(part) = part {
            base["seat_group"] = json!(part.group);
            base["review_group"] = part.record();
            base["head_sha"] = json!(part.manifest.head);
            // Legacy receipt readers already refuse pinned seats. A part becomes eligible
            // only through a consumer that validates the full independent manifest.
            base["spawn_pin"] = json!(true);
            if let Some(replay) = args["card"].get("review_replay_digest") {
                base["review_replay_digest"] = replay.clone();
            }
        }
        if let Some(head) = args["card"]["review_shadow_for"].as_str() {
            base["review_shadow_for"] = json!(head);
            base["spawn_pin"] = json!(true);
        }
        // D-6652: a Claude writer routed only while the Codex lead is limited records why.
        if plan["reasons"]
            .as_array()
            .is_some_and(|reasons| reasons.iter().any(|r| r == "codex_limited"))
        {
            base["route_reason"] = json!("codex_limited");
        }
        if role == "review" {
            base["given_writer_families"] =
                args.get("writer_families").cloned().unwrap_or(json!([]));
            base["review_base"] = args["card"]["diff_ref"]
                .get("base_sha")
                .or_else(|| args["card"]["diff_ref"].get("base"))
                .cloned()
                .unwrap_or(Value::Null);
        }
        if let Some(review) = review {
            review.apply(&mut base);
        }
        let pre_isolate_cwd = launch.cwd.clone();
        let item_keys: Vec<_> = args["card"]["item_key"]
            .as_str()
            .map(str::to_owned)
            .into_iter()
            .collect();
        let checkout = if !dry
            && role == "review"
            && args.get("seats") == Some(&json!(true))
            && !crate::cli_review::eligible(leg)
        {
            let reference = &args["card"]["diff_ref"];
            let head = reference["head_sha"]
                .as_str()
                .or_else(|| reference["head"].as_str())
                .filter(|head| pg_worker_core::lane_delete::valid_sha(head))
                .ok_or_else(|| internal("review seat requires a pinned HEAD"))?;
            let checkout =
                crate::cli_review::pinned_clone(&launch.cwd, head, Some(run_id), &item_keys)?;
            base["head_sha"] = json!(head);
            launch.cwd = checkout.path().into();
            Some(checkout)
        } else {
            crate::cli_review::isolate(
                &mut launch,
                leg,
                base["head_sha"].as_str(),
                (!dry).then_some(run_id),
                &item_keys,
            )?
        };
        if checkout.is_some() {
            base["review_checkout"] = json!(launch.cwd);
        }
        if let Some(part) = part {
            crate::review_part_scope::attach(part, &mut launch, leg, run_id, dry)?;
        }
        base.as_object_mut()
            .unwrap()
            .extend(admission_fields.as_object().unwrap().clone());
        if role == "review" {
            let requested = args["card"].get("expected_test");
            let receipt = crate::review_check_receipt::Attempt {
                requested,
                previous: None,
                head: base["head_sha"].as_str(),
                checkout: checkout
                    .as_ref()
                    .map(pg_worker_core::work_copies::Disposable::path),
                dry_run: dry,
            }
            .admit()?;
            if let Some(receipt) = receipt {
                base["review_check_receipt"] = receipt;
                base["review_expected_test"] = args["card"]["expected_test"].clone();
            }
        }
        if !dry && base["writer_round"].is_u64() {
            base["round_work_before"] = json!(crate::round_progress::work_fingerprint(&launch.cwd));
        }
        let allow_shas = allow_shas(args, &launch, &pre_isolate_cwd, base["head_sha"].as_str());
        store_prompt(state, run_id, &mut launch, &mut base, dry, &allow_shas)?;
        if let Some(warnings) = launch.warnings {
            base["warnings"] = json!(warnings);
        }
        let mut events: Vec<Value> = launch
            .events
            .unwrap_or_default()
            .into_iter()
            .map(Value::Object)
            .collect();
        crate::records::annotate_item(&mut base, &args["card"], &mut events);
        if plan["effort"].is_object() {
            base["attempt_capture"] = json!(1);
            if let Some(assigned) = plan["effort"]["lowered"].as_str() {
                events.push(json!({"event":"effort_level_lowered",
                    "ts":pg_worker_core::run::finalize::now(),
                    "item":base["item_key"].as_str().unwrap_or("adhoc"),
                    "assigned":assigned, "reason":plan["effort"]["reason"]}));
            }
        }
        if !dry && crate::gitconfig_guard::writer_role(role) {
            let dir = crate::gitconfig_guard::run_dir(state, run_id)
                .map_err(|_| internal("invalid run id"))?;
            match crate::gitconfig_guard::capture(&launch.cwd, &dir) {
                Ok(armed) => base["gitconfig_guard"] = json!(armed),
                Err(_) => {
                    base["events"] = json!(events);
                    base["reason"] = json!("gitconfig_capture_refused");
                    return Ok(create(state, run_id, host, base, Status::Refused)?.to_value());
                }
            }
        }
        let attempt_id = book_attempt(&mut base, leg);
        if dry {
            let mut tail = format!("[dry-run] Planned command: {}", launch.argv.join(" "));
            if let Some(stdin) = &launch.stdin {
                tail.push_str(&format!(" [stdin: {} bytes]", stdin.len()));
            }
            base["stdout_tail"] = json!(tail);
            base["pid"] = Value::Null;
            base["exit_code"] = json!(0);
            base["events"] = json!(events);
            base["chosen_leg"] = leg.clone();
            base["served_model"] = leg["model"].clone();
            base["served_family"] = leg["family"].clone();
            let mut record = create(state, run_id, host, base, Status::DryRun)?;
            finish(&mut record, Status::DryRun, leg, attempt_id);
            record
                .save()
                .map_err(|_| internal("could not save run record"))?;
        } else {
            base.as_object_mut().unwrap().remove("job_id");
            let followup = (part.is_none()
                && crate::seat_admission::automatic_review(args)
                && crate::seat_fallback::smart_alternates(plan).is_some())
            .then(|| crate::seat_fallback::Followup::new(self, host));
            let mut finish = crate::review_retry::hook_with_group(
                args.clone(),
                leg.clone(),
                attempt_id,
                checkout,
                allow_shas.clone(),
                None,
                followup,
            );
            if role == "review" {
                finish = crate::review_cargo::finishing(state, run_id, &launch.env, finish);
            }
            let home = std::env::home_dir().unwrap_or_default();
            let uv_env = pg_spawnd::uv_guard::project_environment(&launch.cwd, &home)
                .map_err(crate::placement::parameter)?;
            let spec = RunSpec {
                run_id: run_id.to_owned(),
                job_id: job_id.to_owned(),
                program: launch.argv[0].clone().into(),
                args: launch.argv[1..].iter().map(Into::into).collect(),
                cwd: launch.cwd,
                env: launch
                    .env
                    .into_iter()
                    .map(|(k, v)| (k.into(), v.into()))
                    .chain(uv_env.map(|path| {
                        (
                            pg_spawnd::uv_guard::PROJECT_ENV.into(),
                            path.into_os_string(),
                        )
                    }))
                    .collect(),
                stdin: launch.stdin.map(String::into_bytes),
                base: base.as_object().unwrap().clone(),
                events: events.clone(),
                finish: Some(finish),
                allow_shas,
            };
            match self.supervisor.start(spec) {
                Ok(()) => {}
                Err(SupervisorError::QueueFull) => {
                    base["events"] = json!(events);
                    base["refusal"] = json!("QueueFull");
                    base["error"] = json!("run queue full");
                    base["exit_code"] = json!(2);
                    return Ok(create(state, run_id, host, base, Status::Refused)?.to_value());
                }
                Err(SupervisorError::DuplicateRun) => {
                    return Err(internal("run id already started by this supervisor"));
                }
                Err(_) => return Err(internal("could not start run")),
            }
        }
        self.jobs
            .lock()
            .unwrap()
            .insert(job_id.to_owned(), run_id.to_owned());
        Ok(json!({"run_id": run_id, "status": if dry { "dry_run" } else { "queued" }}))
    }
}

/// Resolve the writer's explicit checkout before launching Muse.
pub(crate) fn muse_writer_checkout(args: &Args, fallback: PathBuf) -> PathBuf {
    args.get("cwd")
        .and_then(Value::as_str)
        .or_else(|| args["card"]["cwd"].as_str())
        .or_else(|| args["card"]["repo"].as_str())
        .map_or(fallback, PathBuf::from)
}
pub(crate) fn allow_shas(
    args: &Args,
    launch: &crate::launch::LaunchSpec,
    pre_isolate_cwd: &Path,
    review_head: Option<&str>,
) -> BTreeSet<String> {
    let mut shas = BTreeSet::new();
    let diff_ref = args
        .get("card")
        .and_then(|c| c.get("diff_ref"))
        .unwrap_or(&Value::Null);
    let diff_repo = diff_ref
        .get("repo")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .or_else(|| {
            diff_ref
                .get("repo_id")
                .and_then(Value::as_str)
                .and_then(|id| {
                    crate::prompt::repos()
                        .get(id)
                        .map(|e| PathBuf::from(&e.root))
                })
                .filter(|p| p.is_dir())
        })
        .unwrap_or_else(|| pre_isolate_cwd.to_path_buf());
    for key in ["head", "head_sha", "base", "base_sha"] {
        if let Some(rev) = diff_ref.get(key).and_then(Value::as_str) {
            if let Some(sha) = pg_worker_core::run::scrub::resolve_commit_sha(&diff_repo, rev) {
                shas.insert(sha);
            }
        }
    }
    if let Some(head) = review_head {
        if head.len() == 40 && head.bytes().all(|b| b.is_ascii_hexdigit()) {
            shas.insert(head.to_ascii_lowercase());
        }
    }
    if let Some(prompt) = launch.prompt.as_deref() {
        shas.extend(pg_worker_core::run::scrub::collect_prompt_commit_shas(
            &launch.cwd,
            prompt,
        ));
    }
    shas
}
pub(crate) fn store_prompt(
    state: &Path,
    id: &str,
    launch: &mut crate::launch::LaunchSpec,
    base: &mut Value,
    dry: bool,
    allow_shas: &BTreeSet<String>,
) -> Result<(), ToolError> {
    use sha2::{Digest, Sha256};
    let missing = || internal("launch prompt missing");
    let raw = launch.prompt.as_ref().ok_or_else(missing)?;
    let argv = &launch.argv;
    // Short substrings of flags/model names are not evidence of a task carrier.
    let mut carriers = argv.iter().chain(launch.env.values());
    let exposed = carriers.any(|s| s == raw || (raw.len() >= 16 && s.contains(raw)));
    if !raw.is_empty() && exposed {
        return Err(internal("launch prompt must not be in argv or env"));
    }
    let prompt = pg_worker_core::redact::redact_with_allowlist(raw, allow_shas);
    if launch.split_inline_diff {
        return Err(internal(
            "a split preparation cannot be dispatched directly",
        ));
    }
    crate::prompt::check_prepared_prompt(launch, &prompt)?;
    match launch.stdin.as_mut() {
        Some(stdin) if stdin == raw => *stdin = prompt.clone(),
        Some(stdin) => {
            let mut event: Value =
                serde_json::from_str(stdin).map_err(|_| internal("invalid prompt stream"))?;
            let stream = argv
                .windows(2)
                .any(|w| w == ["--input-format", "stream-json"]);
            if !stream
                || event["event"] != "user"
                || event["message"]["content"].as_str() != Some(raw)
            {
                return Err(internal("launch prompt carriers differ"));
            }
            event["message"]["content"] = json!(prompt);
            *stdin = event.to_string() + "\n";
        }
        None if !raw.is_empty() => return Err(internal("launch prompt carrier missing")),
        None => {}
    }
    if let Some(warnings) = &mut launch.warnings {
        for warning in warnings {
            *warning = pg_worker_core::redact::redact(warning);
        }
    }
    if let Some(events) = &mut launch.events {
        for event in events {
            let clean = pg_worker_core::redact::redact(&Value::Object(event.clone()).to_string());
            *event = serde_json::from_str(&clean)
                .map_err(|_| internal("could not redact launch event"))?;
        }
    }
    let path = pg_worker_core::run::record::run_dir(state, id)
        .map_err(|_| internal("invalid run id"))?
        .join("prompt.txt");
    if let Some(carrier) = argv
        .windows(2)
        .find(|args| args[0] == "--prompt-file")
        .filter(|_| {
            Path::new(&argv[0])
                .file_stem()
                .is_some_and(|name| name.eq_ignore_ascii_case("muse"))
        })
    {
        let absolute = std::path::absolute(&path).map_err(|_| internal("invalid prompt path"))?;
        if Path::new(&carrier[1]) != absolute || launch.stdin.as_deref() != Some(prompt.as_str()) {
            return Err(internal(
                "launch prompt file does not match the stored prompt",
            ));
        }
        launch.stdin = None;
    }
    if !dry {
        pg_worker_core::run::record_io::atomic_write_private(&path, prompt.as_bytes())
            .map_err(|_| internal("could not save prompt"))?;
    }
    base["prompt_sha256"] = json!(format!("{:x}", Sha256::digest(prompt.as_bytes())));
    base["wake_variant"] = json!("initial");
    launch.prompt = Some(prompt);
    Ok(())
}
fn internal(message: &str) -> ToolError {
    ToolError::Internal(message.into())
}
pub(crate) fn create(
    state: &Path,
    id: &str,
    host: &str,
    base: Value,
    status: Status,
) -> Result<RunRecord, ToolError> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64();
    RunRecord::create(
        state,
        id,
        host,
        base.as_object().unwrap().clone(),
        status,
        now,
    )
    .map_err(|_| internal("could not save run record"))
}
pub(crate) fn terminal(record: &Value) -> bool {
    record["status"]
        .as_str()
        .and_then(Status::parse)
        .is_some_and(Status::is_terminal)
}

pub(crate) fn wait(state: &Path, id: &str, timeout: Duration) -> Result<Value, ToolError> {
    wait_until(state, id, |_, elapsed| elapsed >= timeout)
}

/// Read until the run ends or reaches the caller's wait condition, such as a first heartbeat.
fn wait_until(
    state: &Path,
    id: &str,
    done: impl Fn(&Value, Duration) -> bool,
) -> Result<Value, ToolError> {
    let began = Instant::now();
    loop {
        let record = crate::records::read_record(state, &json!(id))?;
        if terminal(&record) || done(&record, began.elapsed()) {
            return Ok(record);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}
pub(crate) fn wait_many(
    state: &Path,
    ids: &[String],
    timeout: Duration,
) -> Result<Vec<Value>, ToolError> {
    let began = Instant::now();
    loop {
        let mut records = Vec::with_capacity(ids.len());
        let mut all_done = true;
        for id in ids {
            let record = crate::records::read_record(state, &json!(id))?;
            if !terminal(&record) {
                all_done = false;
            }
            records.push(record);
        }
        if all_done || began.elapsed() >= timeout {
            return Ok(records);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}
fn book_attempt(base: &mut Value, leg: &Value) -> u32 {
    if base.get("attempts").is_none() {
        base["attempts"] = json!([]);
    }
    let attempts = base["attempts"].as_array_mut().unwrap();
    attempts.push(json!({"leg":leg,"status":"running"}));
    u32::try_from(attempts.len()).expect("attempt count fits u32")
}
pub(crate) fn finish(record: &mut RunRecord, status: Status, leg: &Value, attempt_id: u32) {
    finish_with_allowlist(
        record,
        status,
        leg,
        attempt_id,
        &BTreeSet::new(),
        &Value::Null,
    );
}
pub(crate) fn finish_with_allowlist(
    record: &mut RunRecord,
    status: Status,
    leg: &Value,
    attempt_id: u32,
    allow_shas: &BTreeSet<String>,
    card: &Value,
) {
    if crate::cli_review::binding_completed(record) {
        return;
    }
    let diagnostic = crate::gitconfig_guard::guard_diagnostic(record, status, leg, attempt_id);
    let status = crate::gitconfig_guard::enforce(record, status, diagnostic);
    if status != Status::DryRun {
        crate::native_writer_host::outputs::finish_planner_output(record);
    }
    crate::round_progress::finish_round(record, status);
    let mut attempts = match record.get("attempts") {
        None if attempt_id == 1 => vec![json!({"legacy_normalized":true})],
        None => Vec::new(),
        Some(Value::Array(attempts)) => attempts.clone(),
        Some(_) => {
            record.set("attempts_error", json!("attempts must be an array"));
            return;
        }
    };
    let Some(attempt) = attempt_id
        .checked_sub(1)
        .and_then(|index| attempts.get_mut(index as usize))
        .filter(|entry| entry.is_object())
    else {
        record.set("attempts_error", json!("unknown or invalid attempt id"));
        return;
    };
    crate::cli_review::finish(record, status, leg, card);
    // A reviewer that changed its checkout cannot leave a completed attempt
    // or feed its answer to the passing seat/receipt readers.
    let status = if record
        .get("review_binding_error")
        .and_then(Value::as_str)
        .is_some()
    {
        Status::Failed
    } else {
        status
    };
    if status == Status::Completed {
        crate::memory_legs::after_run(record, &crate::memory_legs::Cli);
    }
    let (dry, unwitnessed) = (status == Status::DryRun, json!("unwitnessed"));
    let completion = json!({"leg":leg,"status":status.as_str(),
        "served_model":if dry { &leg["model"] } else { &unwitnessed },
        "served_family":if dry { &leg["family"] } else { &unwitnessed },
        "served_witness_reason":if leg["model"].as_str().is_some_and(|m| m.split('/').next() == Some("omniroute")) {
            "pg-spawnd gateway call-log witness integration unavailable"
        } else { "no authenticated harness telemetry; skipped or unobserved leg" },
        "request_side_model":null,"witness_kind":null,
        "skip_reason":if status == Status::Completed || dry { None } else { record.get("reason") },
        "provider_response":null,"stdout_tail":record.get("stdout_tail"),"stderr_tail":record.get("stderr_tail")});
    let mut completion = completion;
    if let Some(timeout) = record
        .get("review_timeout")
        .filter(|outcome| outcome.is_object())
    {
        completion["review_timeout"] = timeout.clone();
    }
    if record.get("witness_kind").and_then(Value::as_str) == Some("cli_reported") {
        for key in [
            "served_model",
            "served_family",
            "witness_kind",
            "finish_reason",
            "verdict",
        ] {
            completion[key] = record.get(key).cloned().unwrap_or(Value::Null);
        }
    }
    attempt
        .as_object_mut()
        .unwrap()
        .extend(completion.as_object().unwrap().clone());
    record.set("attempts", json!(attempts));
    if record.get("attempts_error").is_some() {
        record.set("attempts_error", Value::Null);
    }
    let chosen = if status == Status::Completed || dry {
        leg.clone()
    } else {
        Value::Null
    };
    record.set("chosen_leg", chosen);
    record.set("writer_family", leg["family"].clone());
    crate::review_retry::witness(record, leg, attempt_id);
    if let Some(state) = record
        .path()
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .map(Path::to_owned)
    {
        let value = record.to_value();
        let (rows, skipped) = crate::evidence_row::adapted(&value);
        if !dry {
            record.set("evidence_unclassified_attempts", json!(skipped));
        }
        if value["role"] == "review" {
            crate::review_artifacts::publish(&state, record, status, allow_shas);
        }
        let role = value["role"].as_str().unwrap_or("");
        if let Ok(store) =
            crate::evidence::EvidenceStore::open(&state, crate::evidence::enabled(&state, role))
        {
            if store.backfill(&crate::records::list_runs(&state)).is_err() {
                record.set("evidence_error", json!("evidence unavailable"));
            }
            for row in rows {
                if store.append(&row).is_err() {
                    record.set("evidence_error", json!("evidence unavailable"));
                }
            }
        }
    }
}
#[cfg(all(test, unix))]
#[path = "runs_output_tests.rs"]
mod output_tests;
#[cfg(all(test, unix))]
#[path = "runs_progress_tests.rs"]
mod progress_tests;
#[cfg(all(test, unix))]
#[path = "runs_record_tests.rs"]
mod record_tests;
#[cfg(all(test, target_os = "linux"))]
#[path = "runs_review_cargo_tests.rs"]
mod review_cargo_tests;
#[cfg(all(test, unix))]
#[path = "runs_tests.rs"]
mod tests;
pub(crate) fn wait_duration(value: Option<&Value>) -> Duration {
    #[allow(clippy::manual_clamp)]
    let seconds = value
        .and_then(Value::as_f64)
        .unwrap_or(0.0)
        .max(0.0)
        .min(3600.0);
    Duration::from_secs_f64(seconds)
}
