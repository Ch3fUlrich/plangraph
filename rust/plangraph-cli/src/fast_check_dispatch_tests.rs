use super::*;
use std::collections::BTreeMap;
use std::sync::Mutex;

fn host(name: &str, floor: u64) -> Candidate {
    Candidate {
        name: name.into(),
        route: None,
        wsl_distro: None,
        wsl_path: None,
        cwd: ".".into(),
        mem_floor_mb: floor,
        cpu_load_threshold: pg_worker_core::host_probe::DEFAULT_CPU_LOAD_THRESHOLD,
    }
}
fn sample(mem: u64, cpus: usize, load1: Option<f64>) -> Sample {
    Sample {
        mem_available_mb: mem,
        cpus,
        load1,
        psi_cpu_avg10: None,
        unavailable: None,
    }
}
const BUSY: &str = r#"{"reason": "host_busy", "load_per_cpu": 0.93, "cpus": 8}"#;

/// Samples by host name; `runs` pops the next outcome per host.
struct Fixture {
    samples: BTreeMap<String, Sample>,
    runs: BTreeMap<String, Vec<Outcome>>,
    sampled: Mutex<Vec<(String, Instant)>>,
    ran: Vec<String>,
}
impl Fixture {
    fn new(samples: &[(&str, Sample)], runs: &[(&str, Vec<Outcome>)]) -> Self {
        Fixture {
            samples: samples
                .iter()
                .map(|(n, s)| (n.to_string(), s.clone()))
                .collect(),
            runs: runs
                .iter()
                .map(|(n, o)| (n.to_string(), o.clone()))
                .collect(),
            sampled: Mutex::default(),
            ran: vec![],
        }
    }
}
impl Fleet for Fixture {
    fn sample(&self, host: &Candidate, cutoff: Instant) -> Option<Sample> {
        self.sampled
            .lock()
            .unwrap()
            .push((host.name.clone(), cutoff));
        self.samples.get(&host.name).cloned()
    }
    fn run(&mut self, host: &Candidate) -> Outcome {
        self.ran.push(host.name.clone());
        self.runs.get_mut(&host.name).unwrap().remove(0)
    }
}
fn out(code: i32, text: &str) -> Outcome {
    Outcome::from_exit(Some(code), false, text.into())
}

#[test]
fn probe_waves_share_an_absolute_cutoff_and_keep_registry_slots() {
    let hosts = ["z", "a", "y", "x", "b"].map(|name| host(name, 1));
    let mut fleet = Fixture::new(
        &[
            ("z", sample(10, 4, Some(1.0))),
            ("y", sample(20, 4, Some(1.0))),
            ("x", sample(30, 4, Some(1.0))),
            ("b", sample(40, 4, Some(1.0))),
        ],
        &[],
    );
    let memories: Vec<_> = collect_samples(&fleet, &hosts.each_ref())
        .into_iter()
        .map(|sample| sample.map(|s| s.mem_available_mb))
        .collect();
    assert_eq!(memories, [Some(10), None, Some(20), Some(30), Some(40)]);

    let calls = fleet.sampled.get_mut().unwrap();
    assert_eq!(calls.len(), hosts.len());
    for (wave, expected) in [
        (&calls[..3], &["a", "y", "z"][..]),
        (&calls[3..], &["b", "x"][..]),
    ] {
        let mut names: Vec<_> = wave.iter().map(|(name, _)| name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(names.as_slice(), expected);
        assert!(wave.iter().all(|(_, cutoff)| *cutoff == wave[0].1));
    }
}

#[test]
fn load_is_normalized_by_cpus_and_unknown_load_is_never_eligible() {
    let h = host("a", 100);
    assert_eq!(load_per_cpu(&sample(1, 8, Some(4.0))), Some(0.5));
    assert_eq!(load_per_cpu(&sample(1, 0, Some(4.0))), None);
    assert_eq!(load_per_cpu(&sample(1, 8, None)), None);
    assert_eq!(load_per_cpu(&sample(1, 8, Some(f64::NAN))), None);
    assert!(!eligible(&h, &sample(1000, 8, None)));
}

#[test]
fn threshold_rejects_load_at_or_above_point_seven_per_cpu() {
    let h = Candidate {
        cpu_load_threshold: MAX_LOAD_PER_CPU,
        ..host("a", 100)
    };
    assert!(eligible(&h, &sample(1000, 10, Some(6.9))));
    assert!(!eligible(&h, &sample(1000, 10, Some(7.0))));
    assert!(!eligible(&h, &sample(1000, 10, Some(9.0))));
}

#[test]
fn default_fast_check_threshold_leaves_room_below_point_eight() {
    let h = host("a", 100);
    assert!(eligible(&h, &sample(1000, 10, Some(7.9))));
    assert!(!eligible(&h, &sample(1000, 10, Some(8.0))));
}

#[test]
fn fast_check_ranking_uses_cpu_pressure_to_break_equal_loads() {
    let hosts = [host("stalled", 1), host("calm", 1), host("equally-calm", 1)];
    let mut pressured = sample(50_000, 8, Some(1.0));
    pressured.psi_cpu_avg10 = Some(65.0);
    let mut calm = sample(10_000, 8, Some(1.0));
    calm.psi_cpu_avg10 = Some(2.0);
    let mut fleet = Fixture::new(
        &[
            ("stalled", pressured),
            ("calm", calm.clone()),
            ("equally-calm", calm),
        ],
        &[("calm", vec![out(0, "ok")])],
    );
    let done = dispatch(&mut fleet, &hosts).unwrap();
    assert_eq!(fleet.ran, ["calm"]);
    assert!(done.attempts[0].reason.contains("psi_avg10=2.00"));
}

#[test]
fn memory_floor_is_inclusive() {
    let h = host("a", 4096);
    assert!(!eligible(&h, &sample(4095, 8, Some(0.0))));
    assert!(eligible(&h, &sample(4096, 8, Some(0.0))));
}

#[test]
fn placement_chooses_the_less_loaded_eligible_host() {
    let hosts = [host("busy", 1), host("calm", 1), host("full", 1_000_000)];
    let mut fleet = Fixture::new(
        &[
            ("busy", sample(10_000, 8, Some(5.0))),
            ("calm", sample(10_000, 8, Some(1.0))),
            ("full", sample(10, 8, Some(0.0))),
        ],
        &[("calm", vec![out(0, "ok")])],
    );
    let done = dispatch(&mut fleet, &hosts).unwrap();
    assert_eq!(fleet.ran, ["calm"]);
    assert_eq!(done.verdict, Verdict::Pass);
}

#[test]
fn no_eligible_host_names_every_rejection() {
    let hosts = [
        host("c", 1),
        Candidate {
            cpu_load_threshold: MAX_LOAD_PER_CPU,
            ..host("a", 1)
        },
        host("b", 1),
    ];
    let mut fleet = Fixture::new(
        &[
            ("a", sample(10_000, 4, Some(3.0))),
            ("b", sample(10_000, 4, None)),
        ],
        &[],
    );
    let error = dispatch(&mut fleet, &hosts).unwrap_err();
    assert_eq!(
        error,
        "no eligible host for fast checks (c: no probe; a: load 0.75 per cpu >= 0.7; b: load unknown)"
    );
    assert!(fleet.ran.is_empty());
}

#[test]
fn host_busy_retries_once_on_another_eligible_host() {
    let hosts = [host("a", 1), host("b", 1)];
    let mut fleet = Fixture::new(
        &[
            ("a", sample(10_000, 8, Some(0.1))),
            ("b", sample(10_000, 8, Some(2.0))),
        ],
        &[("a", vec![out(1, BUSY)]), ("b", vec![out(0, "ok")])],
    );
    let done = dispatch(&mut fleet, &hosts).unwrap();
    assert_eq!(fleet.ran, ["a", "b"]);
    assert_eq!(done.verdict, Verdict::Pass);
    let verdicts: Vec<_> = done.attempts.iter().map(|a| a.verdict).collect();
    assert_eq!(verdicts, [Verdict::HostBusy, Verdict::Pass]);
}

/// A completed loaded-host timeout carries retry evidence in its exit status.
#[test]
fn loaded_host_exit_is_busy_without_a_reason_line() {
    let code = pg_worker_core::fast_check_stamp::HOST_BUSY_EXIT;
    assert_eq!(
        classify(&Outcome::from_exit(Some(code), true, String::new())),
        Verdict::HostBusy
    );
}

/// A slot timeout has its own exit status before any check ran, so it can be retried elsewhere.
#[test]
fn a_busy_cargo_pool_retries_without_a_red_check() {
    let hosts = [host("a", 1), host("b", 1)];
    let mut fleet = Fixture::new(
        &[
            ("a", sample(10_000, 8, Some(0.1))),
            ("b", sample(10_000, 8, Some(2.0))),
        ],
        &[
            (
                "a",
                vec![out(
                    pg_worker_core::fast_check_stamp::BUSY_EXIT,
                    "cargo pool busy",
                )],
            ),
            ("b", vec![out(0, "ok")]),
        ],
    );
    let done = dispatch(&mut fleet, &hosts).unwrap();
    assert_eq!(fleet.ran, ["a", "b"]);
    assert_eq!(done.attempts[0].verdict, Verdict::HostBusy);
    assert_eq!(done.verdict, Verdict::Pass);
}

#[test]
fn a_second_host_busy_is_terminal_and_the_third_host_is_not_tried() {
    let hosts = [host("a", 1), host("b", 1), host("c", 1)];
    let all = sample(10_000, 8, Some(0.1));
    let mut fleet = Fixture::new(
        &[("a", all.clone()), ("b", all.clone()), ("c", all)],
        &[("a", vec![out(1, BUSY)]), ("b", vec![out(1, BUSY)])],
    );
    let done = dispatch(&mut fleet, &hosts).unwrap();
    assert_eq!(fleet.ran, ["a", "b"]);
    assert_eq!(done.verdict, Verdict::HostBusy);
    assert_eq!(done.code, 1);
}

#[test]
fn busy_retry_needs_another_eligible_host() {
    let hosts = [host("a", 1), host("b", 1)];
    let mut fleet = Fixture::new(
        &[
            ("a", sample(10_000, 8, Some(0.1))),
            ("b", sample(10_000, 8, Some(7.0))),
        ],
        &[("a", vec![out(1, BUSY)])],
    );
    let done = dispatch(&mut fleet, &hosts).unwrap();
    assert_eq!(fleet.ran, ["a"]);
    assert_eq!(done.verdict, Verdict::HostBusy);
}

#[test]
fn a_real_test_failure_is_terminal_even_when_text_mentions_busy() {
    let hosts = [host("a", 1), host("b", 1)];
    let all = sample(10_000, 8, Some(0.1));
    let mut fleet = Fixture::new(
        &[("a", all.clone()), ("b", all)],
        &[(
            "a",
            vec![out(
                1,
                "FAILED tests/test_x.py::test_host_busy - assert 1 == 2\n",
            )],
        )],
    );
    let done = dispatch(&mut fleet, &hosts).unwrap();
    assert_eq!(fleet.ran, ["a"]);
    assert_eq!(done.verdict, Verdict::TestFailure);
    assert_eq!(done.code, 1);
}

#[test]
fn only_a_failing_run_can_be_busy() {
    assert_eq!(classify(&out(0, BUSY)), Verdict::Pass);
    assert_eq!(classify(&out(2, BUSY)), Verdict::HostBusy);
    assert_eq!(
        classify(&out(1, "noise\n{\"reason\": \"other\"}\n")),
        Verdict::TestFailure
    );
}

#[test]
fn only_confirmed_exits_can_use_the_bare_busy_marker() {
    let text = "{\"reason\":\"host_busy\"}\n";
    assert_eq!(
        classify(&Outcome::from_exit(Some(1), true, text.into())),
        Verdict::HostBusy
    );
    assert_eq!(classify(&out(255, text)), Verdict::HostBusy);

    let hosts = [host("a", 1), host("b", 1)];
    let facts = sample(4096, 4, Some(0.25));
    for (code, via_ssh) in [(Some(255), true), (None, true), (None, false)] {
        let mut fleet = Fixture::new(
            &[("a", facts.clone()), ("b", facts.clone())],
            &[("a", vec![Outcome::from_exit(code, via_ssh, text.into())])],
        );
        let done = dispatch(&mut fleet, &hosts).unwrap();
        assert_eq!(done.verdict, Verdict::TestFailure);
        assert_eq!(done.code, code.unwrap_or(1));
        assert_eq!(done.output, text);
        assert_eq!(done.attempts.len(), 1);
        assert_eq!(done.attempts[0].verdict, Verdict::TestFailure);
        assert_eq!(fleet.ran, ["a"]);
        assert_eq!(fleet.sampled.get_mut().unwrap().len(), hosts.len());
    }
}

#[test]
fn the_report_counts_busy_retries_apart_from_test_failures() {
    let rows = [
        r#"{"host":"a","attempt":1,"verdict":"host_busy"}"#,
        r#"{"host":"b","attempt":2,"verdict":"pass"}"#,
        r#"{"host":"a","attempt":1,"verdict":"test_failure"}"#,
        "not json",
        r#"{"host":"a","attempt":1,"verdict":"pass"}"#,
    ]
    .join("\n");
    let counts = summarize(&rows);
    assert_eq!(
        (
            counts.passed,
            counts.host_busy,
            counts.test_failure,
            counts.ignored
        ),
        (2, 1, 1, 1)
    );
}

/// Writer checks use a ready remote pool and fall back to the writer when the fleet is full.
#[test]
fn writer_checks_choose_once_with_a_local_fallback() {
    assert_eq!(HOST_BUSY, pg_worker_core::fast_check_stamp::HOST_BUSY);
    let hosts = [host("writer", 1), host("idle", 1)];
    let mut full = sample(10_000, 8, Some(0.0));
    full.unavailable = Some("no Cargo slots".into());
    let idle = sample(10_000, 8, Some(1.0));
    let fleet = Fixture::new(&[("writer", full.clone()), ("idle", idle)], &[]);
    let decision = place_writer(&fleet, &hosts, "writer", &[]).unwrap();
    assert_eq!(decision.host, "idle");
    assert!(decision.reason.contains("load"));
    assert_eq!(fleet.sampled.lock().unwrap().len(), 2);

    let fleet = Fixture::new(&[("writer", full.clone()), ("idle", full)], &[]);
    let decision = place_writer(&fleet, &hosts, "writer", &[]).unwrap();
    assert_eq!(decision.host, "writer");
    assert!(decision.reason.contains("no Cargo slots"));
    assert!(place_writer(&fleet, &hosts, "writer", &["idle".into()]).is_err());
}
