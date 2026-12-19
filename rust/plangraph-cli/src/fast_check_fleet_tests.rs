use super::*;

fn host(route: Option<&str>, distro: Option<&str>) -> Candidate {
    Candidate {
        name: "worker-a".into(),
        route: route.map(Into::into),
        wsl_distro: distro.map(Into::into),
        wsl_path: None,
        cwd: "/srv/it's".into(),
        mem_floor_mb: 0,
        cpu_load_threshold: pg_worker_core::host_probe::DEFAULT_CPU_LOAD_THRESHOLD,
    }
}
fn words(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}
fn args(command: &Command) -> Vec<String> {
    command
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect()
}

#[test]
fn ssh_run_uses_the_bounded_route_and_quotes_one_remote_shell_line() {
    let command = remote_command(
        &host(Some("worker-a"), None),
        &words(&["cargo", "test x"]),
        true,
    )
    .unwrap();
    assert_eq!(
        args(&command),
        [
            "-o",
            "BatchMode=yes",
            "-o",
            "ConnectTimeout=5",
            "--",
            "worker-a",
            "cd '/srv/it'\\''s' && 'cargo' 'test x'"
        ]
    );
}

#[test]
fn a_route_that_could_pass_an_option_is_refused() {
    for route in ["-oProxyCommand=x", "a b", ""] {
        let refused = remote_command(&host(Some(route), None), &words(&["true"]), true);
        assert!(refused.is_err(), "{route}");
    }
}

#[test]
fn a_wsl_host_runs_through_wsl_exec_in_its_checkout() {
    let mut place = host(Some("worker-a"), Some("Ubuntu-24.04"));
    place.cwd = "/srv/plain".into();
    let command = remote_command(&place, &words(&["pg-spawnd", "probe"]), true).unwrap();
    assert_eq!(
        args(&command)[5..],
        [
            "worker-a",
            "wsl.exe",
            "--distribution",
            "Ubuntu-24.04",
            "--cd",
            "/srv/plain",
            "--exec",
            "pg-spawnd",
            "probe"
        ]
    );
    let probe = remote_command(
        &host(Some("worker-a"), Some("Ubuntu")),
        &words(&["x"]),
        false,
    )
    .unwrap();
    assert!(!args(&probe).contains(&"--cd".to_string()));
}

#[test]
fn an_invalid_wsl_distribution_is_refused() {
    for distro in ["-bad", "a b", "x;y", ""] {
        assert!(
            remote_command(&host(Some("worker-a"), Some(distro)), &words(&["x"]), true).is_err()
        );
    }
}

/// The probe and the in-checkout command both resolve tools on the registry's guest PATH.
#[test]
fn wsl_dispatch_uses_the_registry_guest_path() {
    let mut registry = HostRegistry::from_json_str(include_str!(
        "../../../docs/schemas/examples/hosts.example.json"
    ))
    .unwrap();
    registry.self_host = "workstation".into();
    for (path, valid) in [("/opt/worker/bin:/usr/bin", true), ("/bin:%PATH%", false)] {
        registry
            .hosts
            .iter_mut()
            .find(|h| h.id == "code")
            .unwrap()
            .env
            .insert("PATH".into(), path.into());
        let available = candidates(&registry, "plangraph", &["code".into()]).unwrap();
        for in_cwd in [false, true] {
            let command = remote_command(&available[0], &words(&["pg-spawnd", "probe"]), in_cwd);
            if valid {
                assert!(args(&command.unwrap()).ends_with(&words(&[
                    "--exec",
                    "/usr/bin/env",
                    "PATH=/opt/worker/bin:/usr/bin",
                    "pg-spawnd",
                    "probe",
                ])));
            } else {
                assert_eq!(command.unwrap_err(), "invalid WSL PATH");
            }
        }
    }
}

#[test]
fn a_local_host_has_no_remote_command() {
    assert!(remote_command(&host(None, None), &words(&["x"]), true).is_err());
}

#[test]
fn the_verdict_message_says_the_busy_retry_was_exhausted() {
    let message = verdict_error(Verdict::HostBusy, 1);
    assert!(
        message.contains("host_busy") && message.contains("retry"),
        "{message}"
    );
    assert!(!message.contains("every eligible host"), "{message}");
    assert!(verdict_error(Verdict::TestFailure, 3).contains("exit 3"));
}

#[test]
fn wsl_values_with_spaces_are_double_quoted_for_the_windows_shell() {
    let mut place = host(Some("worker-a"), Some("Ubuntu"));
    place.cwd = "/srv/my repo".into();
    let command =
        remote_command(&place, &words(&["cargo", "test", "two words", "a=b"]), true).unwrap();
    assert_eq!(
        args(&command)[5..],
        [
            "worker-a",
            "wsl.exe",
            "--distribution",
            "Ubuntu",
            "--cd",
            "\"/srv/my repo\"",
            "--exec",
            "cargo",
            "test",
            "\"two words\"",
            "a=b"
        ]
    );
}

#[test]
fn wsl_values_with_shell_metacharacters_are_refused() {
    for bad in [
        "a,b", "a&b", "a|b", "a;b", "a\"b", "a'b", "a$b", "a`b", "a%b", "a^b", "a<b", "a>b",
        "a(b)", "a\nb", "",
    ] {
        let mut place = host(Some("worker-a"), Some("Ubuntu"));
        place.cwd = "/srv".into();
        assert!(
            remote_command(&place, &words(&["x", bad]), true).is_err(),
            "{bad:?} as argument"
        );
        place.cwd = bad.into();
        assert!(
            remote_command(&place, &words(&["x"]), true).is_err(),
            "{bad:?} as cwd"
        );
    }
}

#[test]
fn wsl_values_may_hold_non_ascii_letters_but_not_non_ascii_syntax() {
    let mut place = host(Some("worker-a"), Some("Ubuntu"));
    place.cwd = "/srv/dépôt 日本".into();
    let command = remote_command(&place, &words(&["echo", "é"]), true).unwrap();
    assert!(args(&command).contains(&"\"/srv/dépôt 日本\"".to_string()));
    for bad in ["a＆b", "a\u{a0}b", "a\u{2028}b"] {
        assert!(
            remote_command(&place, &words(&["x", bad]), true).is_err(),
            "{bad:?}"
        );
    }
}

#[test]
fn log_attempts_appends_one_row_per_attempt_and_report_reads_the_file_back() {
    use crate::fast_check_dispatch::{Attempt, Done};
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("dispatch.log");
    let attempt = |host: &str, verdict| Attempt {
        host: host.into(),
        verdict,
        reason: "cpu_headroom load_per_core=0.10 psi_avg10=1.00 free_mb=4096".into(),
    };
    let busy_then_pass = Done {
        verdict: Verdict::Pass,
        code: 0,
        output: String::new(),
        attempts: vec![
            attempt("worker-a", Verdict::HostBusy),
            attempt("worker-b", Verdict::Pass),
        ],
    };
    let failed = Done {
        verdict: Verdict::TestFailure,
        code: 1,
        output: String::new(),
        attempts: vec![attempt("worker-a", Verdict::TestFailure)],
    };
    log_attempts(&log, &busy_then_pass).unwrap();
    log_attempts(&log, &failed).unwrap();
    let text = std::fs::read_to_string(&log).unwrap();
    assert_eq!(text.lines().count(), 3, "{text}");
    assert!(text.lines().all(|line| line.contains("cpu_headroom")));
    assert!(
        text.lines().nth(1).unwrap().contains(r#""attempt":2"#),
        "{text}"
    );
    let counts = summarize(&text);
    assert_eq!(
        (
            counts.passed,
            counts.host_busy,
            counts.test_failure,
            counts.ignored
        ),
        (1, 1, 1, 0)
    );
    assert!(run(&["--report".into(), log.to_str().unwrap().into()]).is_ok());
    assert!(log_attempts(&dir.path().join("missing/dispatch.log"), &failed).is_err());
}

#[cfg(unix)]
fn shell(script: &str) -> Command {
    let mut command = Command::new("sh");
    command.args(["-c", script]);
    command
}

#[cfg(unix)]
#[test]
fn a_hanging_remote_probe_times_out_as_no_probe() {
    let started = Instant::now();
    let wait = Duration::from_millis(300);
    let probe = read_probe(shell("sleep 30"), wait, started + wait);
    assert!(probe.is_none());
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
}

#[cfg(unix)]
#[test]
fn a_prompt_remote_probe_is_read_and_a_failing_or_garbled_one_is_not() {
    let wait = Duration::from_secs(10);
    let json = r#"{"host_id":"worker-a","os":"linux","mem_total_mb":2,"mem_available_mb":1,"swap_total_mb":0,"swap_free_mb":0,"cpus":4,"load1":0.5,"load5":null,"load15":null,"ts_ms":1}"#;
    let probe = read_probe(
        shell(&format!("echo '{json}'")),
        wait,
        Instant::now() + wait,
    )
    .unwrap();
    assert_eq!((probe.cpus, probe.mem_available_mb), (4, 1));
    assert!(read_probe(
        shell(&format!("echo '{json}'; exit 3")),
        wait,
        Instant::now() + wait
    )
    .is_none());
    assert!(read_probe(shell("echo nope"), wait, Instant::now() + wait).is_none());
}

#[test]
fn the_probe_deadline_is_short_of_a_minute() {
    assert!(PROBE_TIMEOUT.as_secs() <= 10);
}

#[test]
fn capacity_reports_workers_without_the_dispatch_repository() {
    let host_row = |id, class, max_runs| {
        serde_json::json!({
            "id": id, "class": class, "aliases": [], "transport": "local",
            "os":"linux", "state_dir":"/fixture/state",
            "caps":{"max_runs":max_runs,"max_writers":0,"max_seats":0,"max_sessions":0,"mem_floor_mb":0},
            "warmup":{"warmup_s":0,"ramp_mb":{}}, "session_mb":1, "roles":[], "repos":{}
        })
    };
    let registry: HostRegistry = serde_json::from_value(serde_json::json!({
        "version":1, "self":"inventory", "hosts":[host_row("inventory","server",0), host_row("worker-a","worker",1)]
    })).unwrap();
    let readings = registry_capacity(&registry).unwrap();
    assert_eq!(readings.len(), 1);
    assert_eq!(readings[0].0, "worker-a");
    assert!(readings[0].1.is_none());
}
