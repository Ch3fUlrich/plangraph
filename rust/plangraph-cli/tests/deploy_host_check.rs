#![cfg(unix)]

use pg_worker_core::executable_test_support::write_executable;
use pg_worker_core::hosts::{HostRegistry, Os};
use plangraph_cli::land::deploy_apply::HostCmd;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

const UNIT: &str = r#"
[[unit]]
name = "fixture"
files = ["fixture.service", "fixture.timer"]
enable = "fixture.timer"
hosts = ["all"]
env_files = ["fixture.env"]
first_run = "fixture starts"
"#;

const BINARY: &str = r#"
[[binary]]
package = "fixture"
bin = "fixture"
hosts = ["all"]
first_run = "fixture starts"
"#;

fn manifest(repo: &Path, text: &str) {
    fs::create_dir_all(repo.join("deploy/systemd")).unwrap();
    fs::write(repo.join("deploy/manifest.toml"), text).unwrap();
}

fn check(repo: &Path, home: &Path, unit: &str) -> Output {
    deploy_host(repo, home, "check", unit)
}

/// Run a host deploy operation with only fixture tools on PATH.
fn deploy_host(repo: &Path, home: &Path, operation: &str, unit: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_plangraph"))
        .env_clear()
        .env("HOME", home)
        .env("PATH", home.join("tools"))
        .env("CARGO_TARGET_DIR", home.join("artifacts"))
        .args(["land-train", "deploy-host", "--op", operation, "--unit"])
        .arg(unit)
        .arg("--repo")
        .arg(repo)
        .args(["--rev", "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"])
        .output()
        .unwrap()
}

#[test]
fn the_host_install_dry_run_checks_environment_keys_and_paths() {
    let (repo, home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    manifest(repo.path(), UNIT);
    fs::write(
        repo.path().join("deploy/systemd/fixture.service"),
        "[Service]\nEnvironmentFile=%h/.config/plangraph/fixture.env\n\
         ExecStart=%h/.local/bin/fixture --pins=${PG_PINS} --gh-repo=${PG_GH_REPO}\n",
    )
    .unwrap();
    fs::create_dir_all(home.path().join(".local/bin")).unwrap();
    write_executable(
        home.path().join(".local/bin/fixture"),
        "#!/bin/sh\nexit 99\n",
    );
    let config = home.path().join(".config/plangraph");
    fs::create_dir_all(&config).unwrap();
    let env = config.join("fixture.env");
    fs::write(&env, "PG_GH_REPO=owner/project\n").unwrap();
    let timer = repo.path().join("deploy/systemd/fixture.timer");
    let incomplete_family = check(repo.path(), home.path(), "fixture.service");
    assert_eq!(incomplete_family.status.code(), Some(1));
    assert_eq!(
        incomplete_family.stdout,
        b"MISSING env PG_PINS\nMISSING file deploy/systemd/fixture.timer\n",
    );
    fs::write(timer, "[Timer]\nOnCalendar=daily\n").unwrap();

    let missing_key = check(repo.path(), home.path(), "fixture.service");
    assert_eq!(missing_key.status.code(), Some(1), "{missing_key:?}");
    assert_eq!(missing_key.stdout, b"MISSING env PG_PINS\n");
    assert!(missing_key.stderr.is_empty(), "{missing_key:?}");

    let pins = home.path().join("fixture pins");
    fs::write(
        &env,
        format!("PG_GH_REPO=owner/project\nPG_PINS=\"{}\"\n", pins.display()),
    )
    .unwrap();
    let missing_path = check(repo.path(), home.path(), "fixture.service");
    assert_eq!(missing_path.status.code(), Some(1), "{missing_path:?}");
    assert_eq!(
        String::from_utf8_lossy(&missing_path.stdout),
        format!(
            "MISSING path {}\n",
            pins.display().to_string().replace(' ', "%20")
        ),
    );

    fs::write(&pins, "fixture\n").unwrap();
    let ready = check(repo.path(), home.path(), "fixture.service");
    assert_eq!(ready.status.code(), Some(0), "{ready:?}");
    assert!(
        ready.stdout.is_empty() && ready.stderr.is_empty(),
        "{ready:?}"
    );
}

#[test]
fn the_binary_dry_run_checks_the_release_artifact_and_install_path() {
    let (repo, home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    manifest(repo.path(), BINARY);
    fs::create_dir_all(home.path().join("tools")).unwrap();
    write_executable(home.path().join("tools/host-sync"), "#!/bin/sh\nexit 99\n");
    let cargo = home.path().join("tools/cargo");
    write_executable(&cargo, "#!/bin/sh\nexit 99\n");

    let artifact = home.path().join("artifacts/release/fixture");
    let target = home.path().join(".local/bin");
    let missing = check(repo.path(), home.path(), "bin:fixture");
    assert_eq!(missing.status.code(), Some(1), "{missing:?}");
    assert_eq!(
        String::from_utf8_lossy(&missing.stdout),
        format!(
            "MISSING binary {}\nMISSING path {}\n",
            artifact.display(),
            target.display()
        ),
    );

    fs::create_dir_all(artifact.parent().unwrap()).unwrap();
    write_executable(&artifact, "#!/bin/sh\nexit 99\n");
    fs::create_dir_all(&target).unwrap();
    let destination = target.join("fixture");
    fs::create_dir(&destination).unwrap();
    let occupied = check(repo.path(), home.path(), "bin:fixture");
    assert_eq!(occupied.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&occupied.stdout),
        format!("MISSING path {}\n", destination.display()),
    );
    fs::remove_dir(&destination).unwrap();
    let symlink_target = home.path().join("elsewhere");
    fs::create_dir(&symlink_target).unwrap();
    std::os::unix::fs::symlink(&symlink_target, destination).unwrap();
    let ready = check(repo.path(), home.path(), "bin:fixture");
    assert_eq!(ready.status.code(), Some(0), "{ready:?}");
    assert!(
        ready.stdout.is_empty() && ready.stderr.is_empty(),
        "{ready:?}"
    );
    fs::remove_file(cargo).unwrap();
    let missing_cargo = check(repo.path(), home.path(), "bin:fixture");
    assert_eq!(missing_cargo.status.code(), Some(1));
    assert_eq!(missing_cargo.stdout, b"MISSING binary cargo\n");
}

/// Simulate OpenSSH's command join and a login profile that supplies the deploy tools.
#[test]
fn linux_deploy_probe_enters_the_login_environment() {
    let home = tempfile::tempdir().unwrap();
    let repo = home.path().join("fixture checkout");
    let tools = home.path().join("tools");
    let target = home.path().join("artifacts");
    manifest(&repo, BINARY);
    fs::create_dir(&tools).unwrap();
    fs::create_dir_all(target.join("release")).unwrap();
    fs::create_dir_all(home.path().join(".local/bin")).unwrap();
    for executable in [
        tools.join("host-sync"),
        tools.join("cargo"),
        target.join("release/fixture"),
    ] {
        write_executable(executable, "#!/bin/sh\nexit 99\n");
    }
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_plangraph"), tools.join("plangraph")).unwrap();

    let mut registry = HostRegistry::from_json_str(include_str!(
        "../../../docs/schemas/examples/hosts.example.json"
    ))
    .unwrap();
    registry.self_host = "compact".into();
    let remote = registry
        .hosts
        .iter_mut()
        .find(|host| host.id == "workstation")
        .unwrap();
    remote.os = Os::Linux;
    remote.repos.get_mut("plangraph").unwrap().root = repo.to_str().unwrap().into();
    let probe = HostCmd {
        registry,
        repo_id: "plangraph".into(),
        rev: "a".repeat(40),
    };
    let argv = probe.argv("workstation", "check", "bin:fixture").unwrap();
    let profile = r#"
bash() {
    [ "$1" = -lc ] && [ "$#" = 2 ] || return 99
    PATH="$FIXTURE_LOGIN_PATH" CARGO_TARGET_DIR="$FIXTURE_LOGIN_TARGET" /bin/sh -c "$2"
}
"#;
    let out = Command::new("/bin/sh")
        .env_clear()
        .env("HOME", home.path())
        .env("PATH", "")
        .env("FIXTURE_LOGIN_PATH", tools)
        .env("FIXTURE_LOGIN_TARGET", target)
        .args(["-c", &format!("{profile}{}", argv[7..].join(" "))])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
}

#[test]
fn readback_invokes_check_release_and_treats_an_absent_subcommand_as_stale() {
    let (repo, home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    manifest(repo.path(), BINARY);
    let tools = home.path().join("tools");
    fs::create_dir(&tools).unwrap();
    write_executable(
        tools.join("git"),
        r#"#!/bin/sh
if [ "$3" = rev-parse ]; then
    printf 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n'
fi
"#,
    );
    write_executable(
        tools.join("host-sync"),
        r#"#!/bin/sh
printf '%s\n' "$@" > "$HOME/readback-argv"
printf 'unknown argument --check-release\n' >&2
exit 2
"#,
    );

    let output = deploy_host(repo.path(), home.path(), "read", "bin:fixture");
    let readback: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(readback["is_active"], "stale");
    let invocation = fs::read_to_string(home.path().join("readback-argv")).unwrap();
    assert_eq!(
        invocation.lines().collect::<Vec<_>>(),
        [
            "--check-release",
            repo.path().to_str().unwrap(),
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        ]
    );
}
