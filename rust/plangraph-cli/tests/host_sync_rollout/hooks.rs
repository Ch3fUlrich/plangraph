use super::*;

const PATH: &str = ".local/share/hooks/fixture-bin";

/// Add a hook only to the target revision, with a Git shim observing the checkout update.
fn candidate(hook_bin: &str) -> Fixture {
    let mut fixture = Fixture::new();
    Fixture::git_at(&fixture.repo, &["reset", "--keep", &fixture.tip]);
    fs::create_dir(fixture.repo.join(".claude")).unwrap();
    fs::write(
        fixture.repo.join(".claude/settings.json"),
        json!({"hooks": {"PreToolUse": [{"hooks": [{
            "type": "command",
            "command": format!(r#"sh -c 'exec "$1" example' _ "$HOME/{PATH}""#)
        }]}]}})
        .to_string(),
    )
    .unwrap();
    fs::write(
        fixture.repo.join("deploy/manifest.toml"),
        format!(
            r#"
[[binary]]
package = "fixture"
bin = "{hook_bin}"
hosts = ["all"]
first_run = "fixture runs"
install_paths = [{{ path = "~/{PATH}", hosts = ["all"] }}]
"#
        ),
    )
    .unwrap();
    Fixture::git_at(&fixture.repo, &["add", "."]);
    Fixture::git_at(
        &fixture.repo,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-qm",
            "register fixture hook",
        ],
    );
    fixture.tip = Fixture::git_at(&fixture.repo, &["rev-parse", "HEAD"]);
    let origin = fixture.temp.path().join("origin");
    // The origin already shares the checkout's original objects through a local clone.
    // Fetch the new objects into the fixture origin to simulate a newer remote main.
    Fixture::git_at(
        &origin,
        &["fetch", "-q", fixture.repo.to_str().unwrap(), "main:main"],
    );
    Fixture::git_at(&fixture.repo, &["reset", "--keep", &fixture.base]);
    fs::remove_file(fixture.tools.join("git")).unwrap();
    write_executable(
        fixture.tools.join("git"),
        format!(
            r#"#!/bin/sh
if [ "$1" = merge ]; then
  test -x "$HOME/{PATH}" || {{ echo 'hook absent before merge' >&2; exit 1; }}
  case "$(cat "$HOME/{PATH}")" in
    *'# candidate'*) ;;
    *) echo 'hook stale before merge' >&2; exit 1 ;;
  esac
fi
exec /usr/bin/git "$@"
"#
        ),
    );
    fixture
}

#[test]
fn candidate_hook_is_installed_before_rollout_advances_main() {
    let fixture = candidate("fixture-bin");
    fixture.checks(Some("success"));
    let output = fixture.run();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        Fixture::git_at(&fixture.repo, &["rev-parse", "HEAD"]),
        fixture.tip
    );
    assert_eq!(
        fs::read_to_string(fixture.home.join(PATH)).unwrap(),
        "#!/bin/sh\n# candidate\nexit 0\n"
    );
}

/// A verified build host supplies the candidate hook before checkout advancement.
#[test]
fn build_host_hook_is_installed_before_rollout_without_local_cargo() {
    let fixture = candidate("fixture-bin");
    use_build_host(&fixture);
    write_executable(
        fixture.tools.join("cargo"),
        "#!/bin/sh\necho called > \"$HOME/cargo-called\"\nexit 19\n",
    );

    let output = fixture.run();
    assert!(output.status.success(), "{output:?}");
    assert!(fixture.home.join(PATH).is_file());
    assert!(!fixture.home.join("cargo-called").exists());
}

/// A manifest-only hook builds locally while the controller reuses the marked host binaries.
#[test]
fn manifest_only_hook_is_built_before_advancing_with_a_build_host() {
    let fixture = candidate("fixture-hook");
    let cargo = fixture.tools.join("cargo");
    let base_cargo = fixture.tools.join("fixture-cargo");
    fs::rename(&cargo, &base_cargo).unwrap();
    write_executable(
        &cargo,
        r#"#!/bin/sh
set -eu
case " $* " in
  *' --bin fixture-hook '*)
    mkdir -p "$CARGO_TARGET_DIR/release"
    printf '#!/bin/sh\n# candidate hook\nexit 0\n' > "$CARGO_TARGET_DIR/release/fixture-hook"
    chmod 755 "$CARGO_TARGET_DIR/release/fixture-hook"
    ;;
  *) exec "$HOME/../tools/fixture-cargo" "$@" ;;
esac
"#,
    );
    let source_bin = use_build_host(&fixture);
    assert!(!source_bin.join("fixture-hook").exists());
    write_executable(base_cargo, "#!/bin/sh\nexit 19\n");

    let output = fixture.run();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        fs::read_to_string(fixture.home.join(PATH)).unwrap(),
        "#!/bin/sh\n# candidate hook\nexit 0\n"
    );
    assert_eq!(
        fs::read(fixture.home.join(".local/bin/fixture-bin")).unwrap(),
        fs::read(source_bin.join("fixture-bin")).unwrap()
    );

    Fixture::git_at(&fixture.repo, &["reset", "--keep", &fixture.base]);
    fs::remove_file(cargo).unwrap();
    let preview = fixture.command(&[
        "host-sync",
        "run",
        "--dry-run",
        fixture.config.to_str().unwrap(),
    ]);
    assert_eq!(preview.status.code(), Some(1), "{preview:?}");
    assert!(String::from_utf8_lossy(&preview.stderr).contains("hook build Cargo is unavailable"));
}

/// Seed and mount a release from a producer before returning the consumer to its old revision.
fn use_build_host(fixture: &Fixture) -> PathBuf {
    fixture.checks(Some("success"));
    let producer = fixture.run();
    assert!(producer.status.success(), "{producer:?}");
    let source_state = fixture.temp.path().join("build-state");
    let source_bin = fixture.temp.path().join("build-bin");
    fs::rename(fixture.home.join(".local/state/plangraph"), &source_state).unwrap();
    fs::rename(fixture.home.join(".local/bin"), &source_bin).unwrap();
    fs::remove_file(fixture.home.join(PATH)).unwrap();
    Fixture::git_at(&fixture.repo, &["reset", "--keep", &fixture.base]);
    let mut config: Value = serde_json::from_slice(&fs::read(&fixture.config).unwrap()).unwrap();
    config["build_host"] = json!({"state_dir": source_state, "bin_dir": source_bin});
    fs::write(&fixture.config, config.to_string()).unwrap();
    source_bin
}

#[test]
fn rollout_failure_restores_previous_hook() {
    let fixture = candidate("fixture-bin");
    fixture.checks(Some("success"));
    let path = fixture.home.join(PATH);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let previous = "#!/bin/sh\n# previous hook\nexit 0\n";
    write_executable(&path, previous);
    fs::write(fixture.home.join("broken"), "").unwrap();
    let output = fixture.run();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("dry-run-spawn"));
    assert_eq!(
        Fixture::git_at(&fixture.repo, &["rev-parse", "HEAD"]),
        fixture.base
    );
    assert_eq!(fs::read_to_string(path).unwrap(), previous);
}

#[test]
fn candidate_hook_is_installed_before_manual_refresh_advances_main() {
    let fixture = candidate("fixture-bin");
    let output = fixture.command(&[
        "host-sync",
        "--refresh-main",
        fixture.repo.to_str().unwrap(),
    ]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        Fixture::git_at(&fixture.repo, &["rev-parse", "HEAD"]),
        fixture.tip
    );
    assert!(fixture.home.join(PATH).is_file());
}
