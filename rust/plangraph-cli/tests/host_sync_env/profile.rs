use super::*;

/// A profile update changes the drop-ins and restarts just the live unit with stale values.
#[test]
fn profile_rollout_reads_the_restarted_process_environment() {
    use std::io::Write;
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let profile = home.join("profile.toml");
    // The process filesystem is mounted on any host that can check this fixture's PIDs.
    let mount = Path::new("/proc");
    let cargo_target = mount.join("plangraph/cargo-target");
    let sccache_dir = mount.join("plangraph/sccache");
    let spec = |mount: &Path| {
        format!(
            "host = \"fixture\"\nwriter_places = 4\n[[drives]]\npath = {:?}\nroles = [\"build\", \"worktree\"]\nmin_free_gb = 0\norder = 1\n",
            mount
        )
    };
    let unmounted = home.join("fixture-drive");
    fs::create_dir(&unmounted).unwrap();
    let missing = pg_worker_core::host_profile::HostProfile::parse(&spec(&unmounted)).unwrap();
    let missing = missing.env(&home.to_string_lossy(), 0, &|drive| {
        drive.local_free_gb(home)
    });
    assert!(!missing.contains_key("PLANGRAPH_CARGO_TARGET_DIR"));
    fs::write(&profile, spec(mount)).unwrap();
    let mut before = Command::new("cat")
        .env_clear()
        .env("PLANGRAPH_BUILD_MOUNTS", "old")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut after = Command::new("cat")
        .env_clear()
        .env("PLANGRAPH_BUILD_MOUNTS", mount)
        .env("PLANGRAPH_WORKTREE_MOUNTS", mount)
        .env("PLANGRAPH_BUILD_DRIVE_POLICY", "most-free:0")
        .env("PLANGRAPH_WORKTREE_DRIVE_POLICY", "most-free:0")
        .env("PLANGRAPH_CARGO_TARGET_DIR", &cargo_target)
        .env("SCCACHE_DIR", &sccache_dir)
        .env("PLANGRAPH_WRITER_PLACES", "4")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let bin = home.join("systemctl");
    pg_worker_core::executable_test_support::write_private_executable(
        bin,
        format!(
            r#"#!/bin/sh
case "$2" in
  show) case "$5" in
    pg-spawnd-serve.service) pid={}; [ ! -f "$HOME/restarted" ] || pid={} ;;
    *) pid=0 ;;
  esac
  printf 'LoadState=loaded\nMainPID=%s\n' "$pid" ;;
  try-restart) printf '%s\n' "$3" > "$HOME/restarted"; printf '%s\n' "$3" >> "$HOME/restart-log" ;;
  daemon-reload) ;;
  *) exit 1 ;;
esac
"#,
            before.id(),
            after.id()
        ),
    );
    let config = home.join(".config/plangraph");
    fs::create_dir_all(&config).unwrap();
    fs::write(config.join("plangraph.env"), b"UNRELATED=keep\n").unwrap();
    let xdg = home.join("xdg");
    let apply = || {
        Command::new(env!("CARGO_BIN_EXE_host-sync"))
            .env_clear()
            .env("HOME", home)
            .env("XDG_CONFIG_HOME", &xdg)
            .env("PATH", home)
            .arg("--install-host-profile")
            .arg(&profile)
            .output()
            .unwrap()
    };

    let output = apply();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        fs::read_to_string(home.join("restarted")).unwrap(),
        "pg-spawnd-serve.service\n"
    );
    let env = fs::read_to_string(config.join("plangraph.env")).unwrap();
    let staged = fs::read_to_string(config.join("host-profile.env")).unwrap();
    assert!(staged.contains("PLANGRAPH_WRITER_PLACES=\"4\""));
    let cache_entry = format!("SCCACHE_DIR=\"{}\"\n", sccache_dir.display());
    assert!(staged.contains(&cache_entry));
    assert!(env.contains(&cache_entry));
    assert!(env.contains("UNRELATED=keep\n"));
    for key in ["PLANGRAPH_BUILD_MOUNTS", "PLANGRAPH_WORKTREE_MOUNTS"] {
        assert!(env.contains(&format!("{key}=\"{}\"\n", mount.display())));
    }
    for key in [
        "PLANGRAPH_BUILD_DRIVE_POLICY",
        "PLANGRAPH_WORKTREE_DRIVE_POLICY",
    ] {
        assert!(env.contains(&format!("{key}=\"most-free:0\"\n")));
    }
    assert!(env.contains(&format!(
        "PLANGRAPH_CARGO_TARGET_DIR=\"{}\"\n",
        cargo_target.display()
    )));
    for name in ["pg-spawnd-serve", "pg-feeder", "pg-disk-hygiene"] {
        let drop_in = xdg.join(format!(
            "systemd/user/{name}.service.d/90-plangraph-host-profile.conf"
        ));
        let drop_in = fs::read_to_string(drop_in).unwrap();
        assert!(drop_in.contains("Environment=\"PLANGRAPH_WRITER_PLACES=4\""));
        assert!(!drop_in.contains("EnvironmentFile="));
    }
    // A removed profile key can still come from the operator's environment.
    let mut base = fs::OpenOptions::new()
        .append(true)
        .open(config.join("plangraph.env"))
        .unwrap();
    writeln!(base, "PLANGRAPH_BUILD_MOUNTS={}", mount.display()).unwrap();
    fs::write(&profile, "host = \"fixture\"\nwriter_places = 4\n").unwrap();
    let updated = apply();
    let next = apply();
    for child in [&mut before, &mut after] {
        child.stdin.take().unwrap().flush().unwrap();
        child.wait().unwrap();
    }
    assert!(updated.status.success(), "{updated:?}");
    assert!(next.status.success(), "{next:?}");
    let env = fs::read_to_string(config.join("plangraph.env")).unwrap();
    assert!(env.contains(&format!("PLANGRAPH_BUILD_MOUNTS={}\n", mount.display())));
    let staged = fs::read_to_string(config.join("host-profile.env")).unwrap();
    assert!(!staged.contains("PLANGRAPH_BUILD_MOUNTS"));
    assert!(!staged.contains("SCCACHE_DIR"));
    let restarts = fs::read_to_string(home.join("restart-log")).unwrap();
    assert_eq!(restarts.lines().count(), 2, "{restarts}");
}
