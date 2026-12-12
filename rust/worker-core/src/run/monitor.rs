use super::{
    capture::{self, Capture, CaptureCfg, Stream},
    finalize,
    group::*,
    record::{RunRecord, Status},
    resource::{self, Measurements, ResourceSample},
    review_silence::{ReviewInput, FIRST_OUTPUT_TIMEOUT},
    scrub::Scrubber,
    supervise::*,
};
use serde_json::{json, Value};
use std::{
    io::Write,
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};
#[cfg(test)]
#[path = "monitor_resource_tests.rs"]
mod resource_tests;

pub(super) fn monitor(
    rt: Arc<Runtime>,
    mut spec: RunSpec,
    mut record: RunRecord,
    cancel: Arc<AtomicBool>,
) {
    let mut permit = None; // One run keeps its admission slot across review legs.
    let mut usage = Measurements::default();
    while let Some(next) = attempt(
        rt.clone(),
        spec,
        &mut record,
        cancel.clone(),
        &mut permit,
        &mut usage,
    ) {
        spec = next;
    }
}
fn attempt(
    rt: Arc<Runtime>,
    mut spec: RunSpec,
    record: &mut RunRecord,
    cancel: Arc<AtomicBool>,
    permit: &mut Option<Permit>,
    usage: &mut Measurements,
) -> Option<RunSpec> {
    let mut grouped: Option<Grouped> = None;
    let mut capture = None;
    let mut attempt_usage = None;
    let cancelled = || cancel.load(Ordering::SeqCst) || record_dir_cancelled(&rt, &spec.run_id);
    let result = catch_unwind(AssertUnwindSafe(|| {
        if permit.is_none() {
            // Admission can block; mirror CLI markers into the same flag it observes.
            let admitting = Arc::new(AtomicBool::new(true));
            let (active, flag, runtime, id) = (
                admitting.clone(),
                cancel.clone(),
                rt.clone(),
                spec.run_id.clone(),
            );
            let watcher = thread::spawn(move || {
                while active.load(Ordering::SeqCst) {
                    if record_dir_cancelled(&runtime, &id) {
                        flag.store(true, Ordering::SeqCst);
                    }
                    thread::sleep(Duration::from_millis(10));
                }
            });
            let admission = catch_unwind(AssertUnwindSafe(|| {
                rt.admission.acquire(&spec.run_id, &cancel)
            }));
            admitting.store(false, Ordering::SeqCst);
            let _ = watcher.join();
            let admission = admission.unwrap_or_else(|p| std::panic::resume_unwind(p));
            match admission {
                Admit::Cancelled => return (1, true, StopOutcome::Empty),
                Admit::Refused(reason) => {
                    let _ =
                        record.push_event(json!({"event":"admission_refused", "detail":reason}));
                    record.set("error", json!("admission refused"));
                    record.set("reason", json!("admission refused"));
                    return (1, false, StopOutcome::Empty);
                }
                Admit::Granted(p) => *permit = Some(p),
            }
        }
        if cancelled() {
            return (1, true, StopOutcome::Empty);
        }
        let launch = LaunchSpec {
            program: &spec.program,
            args: &spec.args,
            cwd: &spec.cwd,
            env: &spec.env,
            stdin_piped: spec.stdin.is_some(),
        };
        // From here a crash leaves the launch outcome unknown: the slot restart release keeps
        // a run whose record carries this marker.
        if rt.admission.marks_launch() {
            record.set(super::slot_bind::LAUNCH_STARTED, json!(finalize::now()));
            if !finalize::save(record) {
                // Without the marker a crash would look like a launch that never began.
                launch_error(
                    record,
                    LaunchError::Io(std::io::Error::other("launch marker not persisted")),
                );
                return (1, false, StopOutcome::Empty);
            }
        }
        grouped = match rt.launcher.launch(
            &unit_name(&spec.run_id),
            &launch,
            &rt.cfg.confinement,
            &rt.cfg.limits,
        ) {
            Ok(g) => Some(g),
            Err(e) => {
                launch_error(record, e);
                return (1, false, StopOutcome::Empty);
            }
        };
        let g = grouped.as_mut().unwrap();
        let identity = g.group.identity();
        rt.admission.launched(&spec.run_id, identity);
        #[cfg(windows)]
        record.set("holder_deadline_ms", json!(g.group.holder_deadline_ms()));
        #[cfg(windows)]
        if g.group.holder_no_breakaway() {
            let _ = record.push_event(json!({"event":"holder_no_breakaway"}));
        }
        #[cfg(unix)]
        // SAFETY: getpgid only inspects the spawned child's group membership.
        let pgid = u32::try_from(unsafe { libc::getpgid(identity.pid as i32) }).ok();
        #[cfg(not(unix))]
        let pgid: Option<u32> = None;
        record.set(
            "queued_at",
            record.get("started").cloned().unwrap_or(Value::Null),
        );
        if record
            .get("attempts")
            .and_then(Value::as_array)
            .is_none_or(|a| a.len() <= 1)
        {
            record.set("started", json!(finalize::now()));
        }
        record.set("pid", json!(identity.pid));
        record.set("pid_start", json!(identity.start_time));
        record.set("job_object", json!(cfg!(windows)));
        record.set("job_id", json!(spec.job_id));
        record.set(
            "proc",
            json!({"pid":identity.pid, "start_time":identity.start_time,
                "group":identity.group, "pgid":pgid}),
        );
        let log = record.path().with_file_name("live.log");
        record.set("live_log", json!(log));
        record.set("last_activity_ts", Value::Null);
        let _ = record.transition(Status::Running, finalize::now());
        finalize::save(record);
        let review = ReviewInput::from_record(record, spec.stdin.as_ref().map_or(0, Vec::len));
        let launched = Instant::now();
        let c = Arc::new(Capture::new(CaptureCfg {
            live_log: Some(log),
            live_cfg: Default::default(),
            scrubber: Scrubber::from_env_with_allowlist(&spec.env, &spec.allow_shas),
        }));
        capture = Some(c.clone());
        let mut readers = Vec::new();
        if let Some(pipe) = g.child.stdout.take() {
            let c = c.clone();
            readers.push(thread::spawn(move || {
                capture::pump(pipe, Stream::Stdout, &c)
            }));
        }
        if let Some(pipe) = g.child.stderr.take() {
            let c = c.clone();
            readers.push(thread::spawn(move || {
                capture::pump(pipe, Stream::Stderr, &c)
            }));
        }
        if let (Some(payload), Some(mut pipe)) = (spec.stdin.take(), g.child.stdin.take()) {
            thread::spawn(move || {
                let _ = pipe.write_all(&payload);
            });
        }
        let metrics = attempt_usage.insert(ResourceSample::default());
        let mut probe = resource::probe(g.group.as_ref());
        metrics.observe(probe());
        let mut last = Instant::now();
        let mut seq = 0;
        let mut silent = false;
        let (exit, was_cancelled) = loop {
            if cancelled() {
                break (None, true);
            }
            if record.get("role").and_then(Value::as_str) == Some("review") {
                if let Some(reason) = c.review_quota_reason() {
                    record.set("reason", json!(reason));
                    break (None, false);
                }
            }
            match g.child.try_wait() {
                Ok(Some(s)) => break (Some(s), false),
                Err(_) => break (None, false),
                _ => {}
            }
            if let Some(review) = review
                .as_ref()
                .filter(|review| review.expired(launched.elapsed()) && !c.received_output())
            {
                let _ = record.push_event(review.event());
                record.set("reason", json!(FIRST_OUTPUT_TIMEOUT));
                silent = true;
                break (None, false);
            }
            if last.elapsed() >= rt.cfg.save_every {
                metrics.observe(probe());
                let next = c.snapshot().seq;
                if next != seq {
                    finalize::output(record, &c, false);
                    if finalize::save(record) {
                        seq = next;
                    }
                }
                last = Instant::now();
            }
            thread::sleep(Duration::from_millis(50));
        };
        let stop = stop_group(
            g.group.as_ref(),
            if was_cancelled {
                rt.cfg.grace
            } else {
                Duration::ZERO
            },
            rt.cfg.kill_timeout,
        );
        let exit = exit.or_else(|| g.child.wait().ok());
        // The owned scope may still expose its final counter after the group is empty.
        metrics.observe(probe());
        let deadline = Instant::now() + rt.cfg.reader_grace;
        while readers.iter().any(|h| !h.is_finished()) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        for h in readers {
            if h.is_finished() {
                let _ = h.join();
            }
        }
        c.flush_live();
        (
            if silent {
                1
            } else if record
                .get("reason")
                .and_then(Value::as_str)
                .is_some_and(|s| s.starts_with("review_quota:"))
            {
                7
            } else {
                exit.map(exit_code).unwrap_or(1)
            },
            was_cancelled,
            stop,
        )
    }));
    let (code, cancelled, stop) = result.unwrap_or_else(|_| {
        let _ = record.push_event(json!({"event":"monitor_failed", "error":"panic"}));
        let stop = grouped.as_mut().map_or(StopOutcome::Empty, |g| {
            let s = stop_group(g.group.as_ref(), Duration::ZERO, rt.cfg.kill_timeout);
            let _ = g.child.wait();
            s
        });
        (1, false, stop)
    });
    let held = matches!(stop, StopOutcome::Survivors(_));
    let survivor_cleanup = spec
        .finish
        .as_mut()
        .and_then(FinishHook::take_survivor_cleanup);
    // Cancellation can arrive while stopping the group or draining readers.
    let cancelled =
        cancelled || cancel.load(Ordering::SeqCst) || record_dir_cancelled(&rt, &spec.run_id);
    if let Some(sample) = attempt_usage {
        usage.add_attempt(sample);
    }
    let next = finish_attempt(
        record,
        &mut spec.finish,
        (code, cancelled, stop),
        capture.as_deref(),
        usage,
    );
    if held {
        if let Some(g) = &grouped {
            let mut polls = 0;
            loop {
                if g.group.members().is_ok_and(|p| p.is_empty()) {
                    break;
                }
                polls += 1;
                if polls % 10 == 0 {
                    g.group.kill();
                }
                thread::sleep(rt.cfg.held_poll);
            }
            if let Some(cleanup) = survivor_cleanup {
                if catch_unwind(AssertUnwindSafe(|| cleanup(record))).is_err() {
                    let _ = record.push_event(json!({"event":"survivor_cleanup_hook_failed"}));
                }
                finalize::save(record);
            }
        }
    }
    #[cfg(windows)]
    if let Some(g) = &grouped {
        g.group.terminate();
    }
    drop(grouped);
    next
}

fn finish_attempt(
    record: &mut RunRecord,
    hook: &mut Option<FinishHook>,
    (code, cancelled, stop): (i32, bool, StopOutcome),
    capture: Option<&Capture>,
    usage: &Measurements,
) -> Option<RunSpec> {
    usage.write(record);
    finalize::finish(record, hook, code, cancelled, stop, capture)
}

fn record_dir_cancelled(rt: &Runtime, id: &str) -> bool {
    rt.cfg
        .state_dir
        .join("runs")
        .join(id)
        .join("cancelled")
        .exists()
}
fn exit_code(status: std::process::ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        return code;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return -signal;
        }
    }
    1
}
