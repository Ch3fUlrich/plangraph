use super::*;

#[test]
fn wsl_hop_sets_path() {
    let base = ["wsl.exe", "--distribution", "Ubuntu-24.04", "--exec"];
    assert_eq!(wsl_exec("Ubuntu-24.04", None).unwrap(), base);
    let path = "/srv/worker/.local/bin:/usr/bin:/bin";
    let args = wsl_exec("Ubuntu-24.04", Some(path)).unwrap();
    assert_eq!(args[..4], base);
    assert_eq!(
        args[4..],
        ["/usr/bin/env", "PATH=/srv/worker/.local/bin:/usr/bin:/bin"]
    );
}

#[test]
fn wsl_hop_refuses_invalid_paths() {
    for path in [
        "/bin;&echo",
        "/bin:%TEMP%",
        "/bin:$HOME/bin",
        "/bin\n/bin",
        "/bin::/usr/bin",
        "bin:/usr/bin",
        "",
    ] {
        assert_eq!(
            wsl_exec("Ubuntu", Some(path)).unwrap_err().to_string(),
            "invalid WSL PATH"
        );
    }
    assert!(wsl_exec("Ubuntu & invalid", None).is_err());
}

#[cfg(unix)]
#[test]
fn capture_preserves_the_exit_and_stderr_after_an_executable_stops_being_busy() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("fixture");
    crate::executable_test_support::write_private_executable(
        &script,
        "#!/bin/sh\nprintf '%s\\n' 'sandbox diagnostic' >&2\nexit 1\n",
    );
    let writer = std::fs::OpenOptions::new()
        .write(true)
        .open(&script)
        .unwrap();
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(80));
        drop(writer);
    });

    let result = capture(&mut Command::new(&script), Duration::from_secs(2));
    release.join().unwrap();
    let output = result.expect("retry a temporarily busy executable");
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stderr, b"sandbox diagnostic\n");
}

#[cfg(unix)]
#[test]
fn output_until_kills_a_child_at_its_deadline() {
    let fixture = tempfile::tempdir().unwrap();
    let now = Instant::now();
    let mut cmd = Command::new("sh");
    cmd.current_dir(fixture.path())
        .args(["-c", "(sleep 1; touch leaked) & wait"]);
    let end = now + Duration::from_millis(200);
    let mut started = false;
    let error = capture_until(&mut cmd, Some((end, end)), &mut started, false, Ok).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert!(started);
    assert!(now.elapsed() < Duration::from_secs(2));
    let mut large = Command::new("sh");
    large.args(["-c", "head -c 262144 /dev/zero"]);
    let end = Instant::now() + Duration::from_secs(2);
    let output = capture_until(&mut large, Some((end, end)), &mut false, false, Ok).unwrap();
    assert_eq!(output.stdout.len(), 262144);
    std::thread::sleep(Duration::from_secs(1));
    assert!(!fixture.path().join("leaked").exists());
}
#[cfg(unix)]
#[test]
fn absolute_capture_preserves_input_and_reports_whether_it_started() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("input");
    std::fs::write(&path, vec![b'x'; 262_144]).unwrap();
    let mut command = Command::new("sh");
    command
        .args(["-c", "cat; exit 5"])
        .stdin(File::open(path).unwrap());
    let now = Instant::now();
    let mut started = false;
    let out = capture_until(
        &mut command,
        Some((now + Duration::from_secs(1), now + Duration::from_secs(2))),
        &mut started,
        false,
        Ok,
    )
    .unwrap();
    assert!(started);
    assert_eq!(out.status.code(), Some(5));
    assert_eq!(out.stdout, vec![b'x'; 262_144]);

    let mut started = false;
    let mut missing = Command::new(dir.path().join("absent"));
    assert!(capture_until(&mut missing, None, &mut started, false, Ok).is_err());
    assert!(!started);
}

#[cfg(unix)]
#[test]
fn oversized_spawner_output_keeps_start_attribution() {
    let mut command = Command::new("sh");
    command.args(["-c", "head -c 1048577 /dev/zero"]);
    let end = Instant::now() + Duration::from_secs(2);
    let mut started = false;
    let error = capture_until(&mut command, Some((end, end)), &mut started, true, Ok).unwrap_err();
    assert_eq!(error.to_string(), "command output too large");
    assert!(started);
}

#[test]
fn ssh_routes_preserve_destination_after_option_terminator() {
    // IPv6 destinations are assembled so no address literal sits in the source.
    let gap = ":".repeat(2);
    for destination in [
        "worker-1".to_owned(),
        "worker.example.invalid".to_owned(),
        "worker_alias".to_owned(),
        "build.user@192.0.2.1".to_owned(),
        format!("user@{gap}1"),
        format!("user@[2001:db8{gap}1]"),
    ] {
        let command = ssh(&destination).unwrap();
        let args: Vec<_> = command.get_args().map(|s| s.to_str().unwrap()).collect();
        assert_eq!(
            args,
            [
                "-o",
                "BatchMode=yes",
                "-o",
                "ConnectTimeout=5",
                "--",
                destination.as_str()
            ]
        );
    }
}

#[test]
fn ssh_routes_reject_options_shell_characters_and_malformed_names() {
    for destination in [
        "",
        "-oProxyCommand=evil",
        "user@-worker",
        "@worker",
        "user@",
        "a@b@c",
        "worker other",
        "worker\nother",
        "worker\0other",
        "worker;evil",
        "$(evil)",
        "`evil`",
        "worker'",
        "worker\"",
        "worker\\evil",
        "worker/evil",
        "wörker",
        "[worker]",
        "worker:22",
        "user;evil@worker",
    ] {
        assert!(ssh(destination).is_err(), "accepted {destination:?}");
    }
}
