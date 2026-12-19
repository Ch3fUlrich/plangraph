//! Exercise profiled host-run checkout placement on an injected work mount.
use super::*;

#[test]
fn a_profiled_host_run_uses_the_managed_work_root() {
    let w = profile_world("ordered");
    let root = w.dir.path();
    let mount = root.join("drive-a");
    let managed = mount.join("plangraph/worktrees/origin/runs");
    fs::create_dir_all(mount.join("plangraph/worktrees")).unwrap();
    let profile = root.join("product/configuration/hosts/here.toml");
    let text = fs::read_to_string(&profile)
        .unwrap()
        .replace("build = ", "worktree = ")
        .replace("roles = [\"build\"]", "roles = [\"worktree\"]");
    fs::write(profile, text).unwrap();
    pg_worker_core::executable_test_support::write_executable(
        root.join("bin/mountpoint"),
        "#!/bin/sh\nexit 0\n",
    );
    let out = w.run(&[w.local().to_str().unwrap(), "pwd"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.contains(&format!("{}/host-run-", managed.display())),
        "{stdout}"
    );
    assert_eq!(fs::read_dir(managed).unwrap().count(), 0);
}

#[test]
fn ordered_build_ignores_the_round_robin_counter_but_round_robin_reports_write_errors() {
    for (rule, success) in [("ordered", true), ("round-robin", false)] {
        let w = profile_world(rule);
        let state = w.dir.path().join("xdg-state/plangraph/host-profile-cursor");
        fs::create_dir_all(state.parent().unwrap()).unwrap();
        fs::write(&state, "the cursor directory is obstructed").unwrap();
        let checkout = w.local();
        let out = w.run(&[checkout.to_str().unwrap(), "true"]);
        assert_eq!(
            out.status.success(),
            success,
            "{rule}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        if !success {
            assert!(String::from_utf8_lossy(&out.stderr).contains("drive cursor"));
        }
    }
}
