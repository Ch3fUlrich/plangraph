use super::World;
use plangraph_cli::site::host_run::sh_quote;
use std::{ffi::CString, fs, io::Read, os::unix::ffi::OsStrExt, process::Stdio};
use std::{sync::mpsc, thread, time::Duration};

/// Kill the client after its SSH-side build starts, then wait for remote cleanup.
#[test]
fn dropping_the_client_cancels_the_remote_build_and_cleans_up() {
    let world = World::new();
    let root = world.dir.path();
    let fifo = root.join("build-started");
    let path = CString::new(fifo.as_os_str().as_bytes()).unwrap();
    // SAFETY: path is a NUL-terminated pathname inside the fixture.
    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
    let build = format!(
        "sleep 180 & child=$!; echo \"$child\" > {}; wait \"$child\"",
        sh_quote(&fifo.to_string_lossy())
    );
    let second = root.join("second-build");
    let second_build = format!("touch {}", sh_quote(&second.to_string_lossy()));
    let mut client = world
        .command(&[
            "--host",
            "far",
            world.local().to_str().unwrap(),
            &build,
            &second_build,
        ])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let (started, started_event) = mpsc::channel();
    thread::spawn(move || started.send(fs::read_to_string(fifo)).unwrap());
    let (finished, finished_event) = mpsc::channel();
    let mut output = client.stdout.take().unwrap();
    thread::spawn(move || {
        let mut text = String::new();
        output.read_to_string(&mut text).unwrap();
        let _ = finished.send(text);
    });
    let budget = Duration::from_secs(30);
    let build_pid = started_event.recv_timeout(budget);
    client.kill().unwrap();
    client.wait().unwrap();
    let build_pid: libc::pid_t = build_pid.unwrap().unwrap().trim().parse().unwrap();
    let remote = finished_event.recv_timeout(budget);
    if remote.is_err() {
        // SAFETY: on regression the fixture's own sleeping build still owns this PID.
        unsafe { libc::kill(build_pid, libc::SIGKILL) };
    }
    let remote = remote.expect("the remote build outlived its client");
    assert!(remote.contains("host-run: client disconnected"), "{remote}");
    assert!(!second.exists(), "a second build started after disconnect");
    assert!(fs::read_dir(root.join("work")).unwrap().next().is_none());
    assert!(
        pg_worker_core::cargo_cache::try_exclusive_lease(&root.join("target"))
            .unwrap()
            .is_some()
    );
}
