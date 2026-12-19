use super::{native_writer, writer_effort, Driver, Host, WRITER_EFFORT};
use pg_worker_core::cargo_build_target::{self, Placement};
use pg_worker_core::run::record::valid_run_id;
use pg_worker_core::writer_families::ReviewPython;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

#[cfg(all(test, target_os = "linux"))]
#[path = "native_writer_resume_supervisor_tests.rs"]
mod resume_supervisor_tests;

pub(super) fn read_record(path: &Path) -> Result<Value, String> {
    crate::records::read_record_file(path)
        .map_err(|error| error.into_error_data().message.into_owned())
}

/// Use the receiver's build configuration for launch and saved-run admission.
pub(super) fn cargo_admission(
    value: Option<&Value>,
    resume: bool,
    record: &Value,
) -> Result<Placement, String> {
    let pin = value
        .map(|value| serde_json::from_value::<Placement>(value.clone()))
        .transpose()
        .map_err(|_| "disk_low: invalid admitted cargo target")?;
    let host = record["host"].as_str().unwrap_or("local");
    cargo_build_target::resolve_native(pin.as_ref(), resume, host)
        .map_err(|error| error.to_string())
}

/// Record the native writer process as the owner and supervisor of this activation.
pub(super) fn mark_process(record: &mut Value) {
    let pid = std::process::id();
    record["pid"] = json!(pid);
    record["supervisor_pid"] = json!(pid);
    let fields = record.as_object_mut().unwrap();
    fields.remove("pid_start");
    fields.remove("supervisor_pid_start");
    fields.remove("capacity_wait");
    fields.remove("writer_place_released");
    fields.remove("review_wait_started");
    #[cfg(target_os = "linux")]
    let start = pg_worker_core::run::group_unix::proc_start_time(Path::new("/proc"), pid);
    #[cfg(windows)]
    let start = pg_worker_core::run::group_windows::creation_time(pid);
    #[cfg(not(any(target_os = "linux", windows)))]
    let start: Option<u64> = None;
    if let Some(start) = start {
        record["pid_start"] = json!(start);
        // Supervisor reconciliation compares Linux start ticks only.
        #[cfg(target_os = "linux")]
        {
            record["supervisor_pid_start"] = json!(start);
        }
    }
}

/// Choose the published alpha tip unless the card requests an admitted alternative.
fn writer_base(record: &Value, card: &Value) -> Result<String, String> {
    use super::base::DEFAULT_WRITER_BASE;
    const GOOD: &str = "refs/heads/alpha-good";
    if let Some((base, _)) = super::merge::request(card)? {
        return Ok(base.into());
    }
    let Some(base) = record["base_ref"].as_str() else {
        return Ok(DEFAULT_WRITER_BASE.into());
    };
    if base.is_empty() {
        return Ok(GOOD.into());
    }
    // The transport rewrites a pinned source checkout to a content-addressed placement ref.
    let placement = base
        .strip_prefix("refs/heads/plangraph-placement/")
        .is_some_and(|name| name.len() == 32 && name.bytes().all(|byte| byte.is_ascii_hexdigit()))
        && card["lane_admitted"] == true;
    if matches!(base, GOOD | DEFAULT_WRITER_BASE)
        || placement
        || card["base_reason"]
            .as_str()
            .is_some_and(|why| !why.trim().is_empty())
    {
        Ok(base.into())
    } else {
        Err(format!(
            "native writer: non-alpha base_ref {base} requires base_reason"
        ))
    }
}

impl Host {
    /// Admit the review interpreter before rendering the brief or starting a writer turn.
    pub(super) fn configure_for_run(
        &mut self,
        request: &Value,
        record: &mut Value,
    ) -> Result<(), String> {
        crate::card_sandbox::refuse(&request["card"])?;
        self.effort = super::check_launch_card(&request["card"])?;
        record["effort"] = json!(self.effort);
        record["requested_model"] = json!(super::WRITER_MODEL);
        if record["plan"].is_object() {
            record["plan"]["legs"] = json!([{"id":"native-codex", "model":super::WRITER_MODEL,
                                             "harness":"codex", "effort":self.effort}]);
            record["plan"]["static_v0"] = json!("native-codex");
        }
        let python = super::interpreter::admit_review_python(
            record,
            &self.repo,
            &self.tool_path,
            &self.state,
            &self.run_id,
        )
        .map_err(|reason| format!("review_interpreter_unavailable: {reason}"))?;
        if self.review_cli.is_empty() {
            self.review_cli = vec![
                python
                    .program
                    .to_str()
                    .ok_or("review_interpreter_unavailable: invalid interpreter path")?
                    .into(),
                "-P".into(),
                "-s".into(),
                "-m".into(),
                "plangraph.spawner.cli".into(),
            ];
        }
        self.configure_with_python(request, Some(&python))?;
        if python.supervisor_override
            && std::env::var_os("PG_SPAWND_PYTHON").as_deref() == Some(python.program.as_os_str())
        {
            super::interpreter::save_override(&self.state, &self.run_id, &python)
                .map_err(|reason| format!("review_interpreter_unavailable: {reason}"))?;
        }
        record["review_python"] = json!(python);
        #[cfg(not(test))]
        {
            self.admitted_review_python = Some(python);
        }
        Ok(())
    }
}

impl Host {
    pub(super) fn from_request(
        request: &Value,
        record: &Value,
        record_path: PathBuf,
    ) -> Result<Self, String> {
        let state = record_path
            .ancestors()
            .nth(3)
            .ok_or("record_path has no state root")?
            .to_owned();
        let cwd = PathBuf::from(record["cwd"].as_str().ok_or("worktree path missing")?);
        let reviews = record["review_dir"]
            .as_str()
            .or_else(|| request["card"]["review_dir"].as_str())
            .map(PathBuf::from)
            .unwrap_or_else(|| cwd.join("reviews"));
        Ok(Self {
            cargo_slot: Default::default(),
            #[cfg(test)]
            fixture_build: Default::default(),
            repo: PathBuf::from(record["repo"].as_str().ok_or("repo missing")?),
            run_id: record["run_id"]
                .as_str()
                .filter(|id| valid_run_id(id))
                .ok_or("invalid run id")?
                .into(),
            cwd,
            lab: Default::default(),
            reviews,
            record_path,
            base_ref: record["base_ref"]
                .as_str()
                .map(|base| {
                    if base.is_empty() {
                        "refs/heads/alpha-good"
                    } else {
                        base
                    }
                })
                .unwrap_or(super::base::DEFAULT_WRITER_BASE)
                .into(),
            merge_other: None,
            tool_path: record["tool_path"]
                .as_str()
                .ok_or("tool PATH missing")?
                .into(),
            effort: WRITER_EFFORT.into(),
            state,
            brief: request["prompt"].as_str().unwrap_or("").into(),
            push_ref: request["card"]["push_ref"].as_str().map(str::to_owned),
            #[cfg(test)]
            fast_checks_stand_in: None,
            reviews_started: 0,
            review_override: None,
            review_cli: super::review::review_cli()?,
            python_src: None,
            #[cfg(not(test))]
            admitted_review_python: None,
        })
    }

    /// Configure a resumed writer using its saved interpreter binding.
    pub(super) fn configure(&mut self, request: &Value) -> Result<(), String> {
        #[cfg(not(test))]
        {
            let mut record = match read_record(&self.record_path) {
                Ok(record) => record,
                Err(_) if !self.record_path.try_exists().map_err(|e| e.to_string())? => Value::Null,
                Err(error) => return Err(error),
            };
            self.configure_for_run(request, &mut record)
        }
        #[cfg(test)]
        self.configure_with_python(request, None)
    }

    /// Render the brief and inventory through the interpreter admitted for this activation.
    fn configure_with_python(
        &mut self,
        request: &Value,
        python: Option<&ReviewPython>,
    ) -> Result<(), String> {
        crate::card_sandbox::refuse(&request["card"])?;
        super::check_push_ref(&request["card"])?;
        if let Some((base, other)) = super::merge::request(&request["card"])? {
            self.base_ref = base.into();
            self.merge_other = Some(other.into());
        }
        self.configure_lab(&request["card"])?;
        let prompt = request["prompt"].as_str().ok_or("prompt missing")?;
        // A fresh launch renders before its worktree exists: use the admitted host and repository.
        self.brief = if let Some(host) = request["record"]["host"].as_str() {
            pg_spawnd::batch_writer_brief::render_for_host(prompt, &self.repo, host)?
        } else {
            pg_spawnd::batch_writer_brief::render_in(prompt, &self.repo)?.into_owned()
        };
        if request["card"]["lane_admitted"] == true {
            crate::launch_admission::show_assigned(&mut self.brief, &request["card"]["item_keys"]);
        }
        self.validate_outputs(&request["card"])?;
        if let Some(files) = request["card"]["files"].as_array() {
            let paths = files.iter().filter_map(Value::as_str).collect::<Vec<_>>();
            let required = self.named_tests(python, &self.repo, &paths)?;
            pg_spawnd::batch_writer_brief::include_required_tests(&mut self.brief, &required)?;
        }
        self.effort = writer_effort(&request["card"])?;
        self.review_override = super::review_route::review_override(&request["card"])?;
        Ok(())
    }
}

/// Validate the saved launch record before acquiring run ownership.
pub(crate) fn execute(args: Vec<String>) -> Result<(), String> {
    if cfg!(windows) {
        return Err("native writer requires the POSIX overflow transport in slice 1".into());
    }
    let [request_path] = args.as_slice() else {
        return Err("native-writer requires a private request file".into());
    };
    let (request, request_digest) =
        crate::native_writer_scope::read_request(Path::new(request_path))?;
    let record_path = PathBuf::from(
        request["record_path"]
            .as_str()
            .ok_or("record_path missing")?,
    );
    let mut record = request["record"].clone();
    record
        .as_object_mut()
        .ok_or("native request record must be an object")?
        .remove("review_python");
    let mut owner = crate::writer_control::supervisor_guard(&record_path)?;
    #[cfg(target_os = "linux")]
    super::batch_steps::refuse_legacy(&record_path)?;
    record["native_request_sha256"] = json!(request_digest);
    mark_process(&mut record);
    if !crate::writer_control::claim_launch(&record_path, &record)? {
        return Ok(());
    }
    let directory = record_path.parent().ok_or("record directory missing")?;
    if let Err(reason) = crate::card_sandbox::refuse(&request["card"]) {
        // No disk is selected for a card that is refused: the terminal record names the sandbox.
        return refuse_card(record, &record_path, reason);
    }
    copy_writer_artifacts(&request, &mut record);
    let id = record["run_id"]
        .as_str()
        .filter(|id| valid_run_id(id))
        .ok_or("invalid run id")?;
    let default = directory.join("worktree");
    let admission = (|| {
        let repo = Path::new(record["repo"].as_str().ok_or("repo missing")?);
        let cwd = pg_worker_core::work_disks::repository_directory(
            repo,
            pg_worker_core::work_disks::CheckoutKind::Runs,
        )
        .map_err(|error| error.to_string())?
        .map_or_else(|| default.clone(), |root| root.join(id));
        let placement = cargo_admission(request.get("cargo_build"), false, &record)?;
        Ok::<_, String>((cwd, placement))
    })();
    let (cwd, placement) = match admission {
        Ok(admission) => admission,
        Err(reason) => {
            record["cwd"] = json!(default);
            record["status"] = json!("refused");
            record["exit_code"] = json!(8);
            record["reason"] = json!(reason);
            return pg_worker_core::run::record_io::atomic_write_private(
                &record_path,
                record.to_string().as_bytes(),
            )
            .map_err(|error| error.to_string());
        }
    };
    if let Err(reason) = owner.bind_worktree(&cwd) {
        return refuse_card(record, &record_path, reason);
    }
    record["cwd"] = json!(cwd);
    record["cargo_build"] = json!(placement);
    execute_request(&request, record)
}

/// Publish a named refusal even when no writer worktree was created.
fn refuse_card(mut record: Value, record_path: &Path, reason: String) -> Result<(), String> {
    let state = record_path
        .ancestors()
        .nth(3)
        .ok_or("record_path has no state root")?;
    if record["cwd"].is_null() {
        record["cwd"] = json!(record_path
            .parent()
            .ok_or("record directory missing")?
            .join("worktree"));
    }
    record["status"] = json!("refused");
    record["exit_code"] = json!(5);
    record["reason"] = json!(reason);
    record["requested_model"] = json!(super::WRITER_MODEL);
    record["ended"] = json!(std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64());
    pg_worker_core::run::lifecycle::publish(state, record_path, &record)
        .map_err(|error| error.to_string())
}

/// Reopen a writer after its saved cooperative stop.
pub(crate) fn resume_saved(args: Vec<String>) -> Result<(), String> {
    let [record] = args.as_slice() else {
        return Err("usage: pg-spawnd writer-resume RECORD".into());
    };
    let record = Path::new(record);
    let request_path = record
        .parent()
        .ok_or("writer record directory missing")?
        .join("native-request.json");
    let _supervisor = crate::writer_control::supervisor_guard(record)?;
    let prior = read_record(record)?;
    crate::writer_control::require_clear_recovery(&prior)?;
    let request = crate::native_writer_scope::read_verified_request(&prior, &request_path)?;
    let requested = request["record_path"]
        .as_str()
        .ok_or("writer request record path missing")?;
    if Path::new(requested)
        .canonicalize()
        .ok()
        .zip(record.canonicalize().ok())
        .is_none_or(|(a, b)| a != b)
    {
        return Err("saved writer request names another record".into());
    }
    crate::card_sandbox::refuse(&request["card"])?;
    if let Some(reason) = native_writer::rounds::resume_stop(&prior) {
        return Err(format!(
            "{reason}: native writer stopped by the batch ledger"
        ));
    }
    #[cfg(target_os = "linux")]
    super::batch_steps::check_legacy(&prior)?;
    let id = prior["run_id"].as_str().ok_or("run id missing")?;
    let cwd = Path::new(prior["cwd"].as_str().ok_or("worktree path missing")?);
    pg_worker_core::work_copies::existing_run(id, cwd).map_err(|error| error.to_string())?;
    let placement = cargo_admission(prior.get("cargo_build"), true, &prior)?;
    let attempt = native_writer::next_resume_number(&prior)?;
    let previous = super::ledger::resume_receipt(
        record.parent().ok_or("writer record directory missing")?,
        &prior,
        &prior["final_head"],
    )?;
    let mut resumed = crate::writer_control::take_resume(record)?;
    resumed.as_object().ok_or("invalid saved writer record")?;
    native_writer::clear_ended(&mut resumed, native_writer::SAVED_REOPEN_FIELDS);
    resumed["status"] = json!("running");
    resumed["resume_number"] = json!(attempt);
    resumed["resume_from"] = previous;
    resumed["started"] = json!(pg_worker_core::run::finalize::now());
    resumed["cargo_build"] = json!(placement);
    mark_process(&mut resumed);
    copy_writer_artifacts(&request, &mut resumed);
    execute_request(&request, resumed)
}

/// Retain explicitly named writer artifacts even if disk admission or configuration fails.
fn copy_writer_artifacts(request: &Value, record: &mut Value) {
    if record["review_dir"].is_null() {
        record["review_dir"] = request["card"]["review_dir"].clone();
    }
    for field in ["writer_status_path", "writer_slices_path", "herdr_pane_id"] {
        if let Some(path) = request["card"][field].as_str() {
            record[field] = json!(path);
        }
    }
}

/// Settle launch configuration and run the admitted writer's first turn.
fn execute_request(request: &Value, mut record: Value) -> Result<(), String> {
    let record_path = PathBuf::from(
        request["record_path"]
            .as_str()
            .ok_or("record_path missing")?,
    );
    pg_spawnd::lane_guard::publish_marker(request, &mut record);
    let mut host = Host::from_request(request, &record, record_path)?;
    let _review_owner =
        match crate::launch_admission::claim_review_dir(&host.state, &host.reviews, &host.run_id) {
            Ok(owner) => owner,
            Err(reason) => return refuse_card(record, &host.record_path, reason),
        };
    if let Err(reason) = host.configure_for_run(request, &mut record) {
        record["status"] = json!(if reason.starts_with("output_outside_run:") {
            "refused"
        } else {
            "failed"
        });
        record["exit_code"] = json!(5);
        record["reason"] = json!(reason);
        record["ended"] = json!(pg_worker_core::run::finalize::now());
        return host.save(&record);
    }
    if let Some((leg, reason)) = &host.review_override {
        record["requested_review_leg"] = json!(leg);
        record["review_override_reason"] = json!(reason);
    }
    if let Some(other) = &host.merge_other {
        record["merge"] = json!({"base": host.base_ref, "other": other});
    }
    record["cwd"] = json!(host.cwd);
    host.bind_writer_artifact_paths(&mut record);
    match writer_base(&record, &request["card"]) {
        Ok(base) => host.base_ref = base,
        Err(reason) => {
            record["status"] = json!("refused");
            record["exit_code"] = json!(5);
            record["reason"] = json!(reason);
            return host.save(&record);
        }
    }
    let admission = if record["round_cause"].is_null() {
        match native_writer::rounds::admit(&host.state, request, &mut record) {
            Ok(admission) => Some(admission),
            Err(reason) => return refuse_card(record, &host.record_path, reason),
        }
    } else {
        None
    };
    host.save(&record)?;
    drop(admission);
    let brief = host.brief.clone();
    let finished = native_writer::run(&mut host, record, &brief);
    if finished["reason"] == "uncommitted_edits" {
        return Err(finished["status_line"]
            .as_str()
            .unwrap_or("uncommitted_edits")
            .into());
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn batch_fix_empty_writer_base_uses_green_alpha() {
    for card in [json!({}), json!({"base_reason":"explicit repair"})] {
        assert_eq!(
            writer_base(&json!({"base_ref": ""}), &card).unwrap(),
            "refs/heads/alpha-good",
        );
    }
}

#[test]
fn writer_base_defaults_to_green_alpha_and_requires_a_reason_for_main() {
    assert_eq!(
        writer_base(&json!({}), &json!({})).unwrap(),
        "refs/heads/alpha"
    );
    let main = json!({"base_ref": "refs/heads/main"});
    assert!(writer_base(&main, &json!({}))
        .unwrap_err()
        .contains("requires base_reason"));
    assert_eq!(
        writer_base(&main, &json!({"base_reason": "repair green alpha"})).unwrap(),
        "refs/heads/main"
    );
}

#[test]
fn fix_bhxe_merge_card_base_takes_precedence_over_the_spawn_record() {
    let card = json!({"merge":{"base":"refs/heads/repair","other":"refs/heads/main"}});
    for recorded in ["", "refs/heads/unrelated"] {
        assert_eq!(
            writer_base(&json!({"base_ref":recorded}), &card).unwrap(),
            "refs/heads/repair"
        );
    }
}

#[path = "native_writer_resume.rs"]
mod resume;
pub(crate) use resume::resume;
