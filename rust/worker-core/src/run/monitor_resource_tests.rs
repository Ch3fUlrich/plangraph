use super::*;
use crate::run::resource::{Measurements, ResourceSample};

#[test]
fn sampled_usage_survives_ordinary_completion_and_loading() {
    let state = tempfile::tempdir().unwrap();
    let mut record = RunRecord::create(
        state.path(),
        "run-fixture",
        "fixture",
        Default::default(),
        Status::Running,
        1.0,
    )
    .unwrap();
    let mut first = ResourceSample::default();
    first.observe(ResourceSample {
        rss_bytes: Some(72 * 1024 * 1024),
        cpu_ms: Some(250),
    });
    first.observe(ResourceSample {
        rss_bytes: Some(48 * 1024 * 1024),
        cpu_ms: Some(750),
    });
    // A disappearing sample at exit cannot erase an earlier observation.
    first.observe(ResourceSample::default());
    let mut usage = Measurements::default();
    usage.add_attempt(first);
    usage.add_attempt(ResourceSample {
        rss_bytes: Some(63 * 1024 * 1024),
        cpu_ms: Some(2000),
    });

    let mut hook = Some(FinishHook::new(|record, status| {
        assert_eq!(status, Status::Completed);
        assert_eq!(record.get("peak_rss_mb"), Some(&json!(72)));
        assert_eq!(record.get("cpu_seconds"), Some(&json!(2.75)));
        None
    }));
    finish_attempt(
        &mut record,
        &mut hook,
        (0, false, StopOutcome::Empty),
        None,
        &usage,
    );
    let saved = RunRecord::read(state.path(), "run-fixture")
        .unwrap()
        .to_value();
    assert_eq!(saved["status"], "completed");
    assert_eq!(saved["peak_rss_mb"].as_u64(), Some(72));
    assert_eq!(saved["cpu_seconds"].as_f64(), Some(2.75));
}

#[test]
fn an_unmeasured_attempt_does_not_publish_a_partial_run_total() {
    let state = tempfile::tempdir().unwrap();
    let mut record = RunRecord::create(
        state.path(),
        "run-fixture",
        "fixture",
        Default::default(),
        Status::Running,
        1.0,
    )
    .unwrap();
    let mut usage = Measurements::default();
    usage.add_attempt(ResourceSample {
        rss_bytes: Some(63 * 1024 * 1024),
        cpu_ms: Some(2000),
    });
    usage.add_attempt(ResourceSample {
        rss_bytes: Some(72 * 1024 * 1024),
        cpu_ms: None,
    });
    finish_attempt(
        &mut record,
        &mut None,
        (0, false, StopOutcome::Empty),
        None,
        &usage,
    );
    let saved = RunRecord::read(state.path(), "run-fixture")
        .unwrap()
        .to_value();
    assert_eq!(saved["peak_rss_mb"].as_u64(), Some(72));
    assert!(saved.get("cpu_seconds").is_none());
}

#[cfg(target_os = "linux")]
#[test]
fn owned_scope_samples_reach_the_terminal_record() {
    use crate::run::group_unix::{Roots, UnixGroup};
    use std::fs;

    let state = tempfile::tempdir().unwrap();
    let scope = state.path().join("fixture.scope");
    let proc_root = state.path().join("proc");
    fs::create_dir(&scope).unwrap();
    fs::write(scope.join("cpu.stat"), "usage_usec 2750000\n").unwrap();
    fs::write(scope.join("cgroup.procs"), "101\n102\n").unwrap();
    // SAFETY: sysconf supplies the native test process page size.
    let page_bytes = u64::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).unwrap();
    for (pid, mib) in [(101, 48u64), (102, 24u64), (103, 96u64)] {
        let process = proc_root.join(pid.to_string());
        fs::create_dir_all(&process).unwrap();
        let mut fields = ["0"; 20];
        fields[0] = "S";
        fields[2] = "101";
        fields[19] = "42";
        fs::write(
            process.join("stat"),
            format!("{pid} (fixture) {}", fields.join(" ")),
        )
        .unwrap();
        fs::write(
            process.join("statm"),
            format!("99999 {}\n", mib * 1024 * 1024 / page_bytes),
        )
        .unwrap();
    }
    let group = UnixGroup {
        identity: Identity {
            pid: 101,
            start_time: Some(42),
            group: Some(scope.to_string_lossy().into_owned()),
        },
        roots: Roots {
            proc: proc_root.clone(),
            ..Default::default()
        },
    };
    let mut probe = resource::linux_probe(&group, &proc_root);
    let mut usage = Measurements::default();
    usage.add_attempt(probe());
    let mut record = RunRecord::create(
        state.path(),
        "run-fixture",
        "fixture",
        Default::default(),
        Status::Running,
        1.0,
    )
    .unwrap();
    finish_attempt(
        &mut record,
        &mut None,
        (0, false, StopOutcome::Empty),
        None,
        &usage,
    );
    let saved = RunRecord::read(state.path(), "run-fixture")
        .unwrap()
        .to_value();
    assert_eq!(saved["status"], "completed");
    assert_eq!(saved["peak_rss_mb"].as_u64(), Some(72));
    assert_eq!(saved["cpu_seconds"].as_f64(), Some(2.75));
}
