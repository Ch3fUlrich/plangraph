use super::*;

/// State shared by the fixture hosts for this GitHub repository.
fn shared(fixture: &Fixture) -> PathBuf {
    fixture.shared.join("example~fixture")
}

/// Marker for the candidate under test.
fn marker(fixture: &Fixture, suffix: &str) -> PathBuf {
    shared(fixture).join(format!("{}.{suffix}", fixture.tip))
}

/// All three probes can recover from one failure within the same activation.
#[test]
fn transient_binary_keeper_and_spawn_failures_are_retried() {
    let fixture = first_cycle::known_good_fixture();
    fixture.checks(Some("success"));
    for tool in ["fixture-whoami", "fixture-spawn"] {
        write_executable(
            fixture.tools.join(tool),
            format!(
                "#!/bin/sh\nset -eu\nfirst=\"$HOME/{tool}.calls\"\nif [ ! -f \"$first\" ]; then echo call > \"$first\"; exit 1; fi\necho call >> \"$first\"\n"
            ),
        );
    }
    let cargo = fixture.tools.join("cargo");
    let script = fs::read_to_string(&cargo)
        .unwrap()
        .replace("\r\n", "\n")
        .replace("fixture-bin", "pg-spawnd");
    let (metadata_script, _) = script.split_once("else\n").unwrap();
    write_executable(cargo, format!("{metadata_script}fi\n"));
    // Seed the build output so the fake Cargo only needs to provide metadata.
    let release = fixture.home.join("target/release");
    fs::create_dir_all(&release).unwrap();
    write_executable(
        release.join("pg-spawnd"),
        r#"#!/bin/sh
set -eu
[ "$*" = "health probe --json" ] || exit 9
first="$HOME/pg-spawnd.calls"
if [ ! -f "$first" ]; then echo call > "$first"; exit 1; fi
echo call >> "$first"
"#,
    );

    let result = fixture.run();
    assert!(result.status.success(), "{result:?}");
    for tool in ["pg-spawnd", "fixture-whoami", "fixture-spawn"] {
        assert_eq!(
            fs::read_to_string(fixture.home.join(format!("{tool}.calls"))).unwrap(),
            "call\ncall\n"
        );
    }
    assert!(!marker(&fixture, "pending").exists());
    assert!(!marker(&fixture, "bad").exists());
    assert!(!fixture.home.join("requests").exists());
}

/// Use a pre-activation failed-unit list and compare unit names independently of decoration.
#[test]
fn reports_only_units_that_first_fail_after_activation() {
    for newly_failed in [false, true] {
        let fixture = first_cycle::known_good_fixture();
        fixture.checks(Some("success"));
        if newly_failed {
            fs::write(fixture.home.join("new-failure"), "").unwrap();
        }
        write_executable(
            fixture.tools.join("systemctl"),
            r#"#!/bin/sh
set -eu
[ "$2" = "list-units" ] || exit 0
if [ "$(cat rust/source)" = "old" ]; then
    printf '● already-failed.service loaded failed failed Old failure\n'
else
    printf 'already-failed.service loaded failed failed Old failure\n'
    if [ -f "$HOME/new-failure" ]; then
        printf '● newly-failed.service loaded failed failed New failure\n'
    fi
fi
"#,
        );
        let result = fixture.run();
        if newly_failed {
            assert_eq!(result.status.code(), Some(1), "{result:?}");
            assert!(
                String::from_utf8_lossy(&result.stderr)
                    .contains("units newly failed: newly-failed.service\n"),
                "{result:?}"
            );
            assert!(marker(&fixture, "pending").is_file());
        } else {
            assert!(result.status.success(), "{result:?}");
            assert!(marker(&fixture, "first.good").is_file());
        }
        assert!(!marker(&fixture, "bad").exists());
    }
}

/// A running retry inherits only the latest completed result before activation.
#[test]
fn reports_running_retry_as_new_only_when_last_invocation_did_not_fail() {
    for last_result in [
        Some("be02cf6855d2428ba40df7e9d022f03d"),
        Some("7ad2d189f7e94e70a38c781354912448"),
        None,
    ] {
        let fixture = first_cycle::known_good_fixture();
        fixture.checks(Some("success"));
        write_executable(
            fixture.tools.join("systemctl"),
            r#"#!/bin/sh
set -eu
[ "$2" = "list-units" ] || exit 0
case "$3:$(cat rust/source)" in
    --state=activating:old) printf 'retry.service loaded activating start Timer retry\n' ;;
    --state=failed:new) printf 'retry.service loaded failed failed Timer retry\n' ;;
esac
"#,
        );
        let history = last_result
            .map(|id| json!({"MESSAGE_ID": id}).to_string())
            .unwrap_or_default();
        write_executable(
            fixture.tools.join("journalctl"),
            format!(
                r#"#!/bin/sh
set -eu
case " $* " in
    *" --until=@"*" USER_UNIT=retry.service "*) ;;
    *) exit 2 ;;
esac
printf '%s\n' '{history}'
"#,
            ),
        );
        let result = fixture.run();
        let previously_failed = last_result == Some("be02cf6855d2428ba40df7e9d022f03d");
        assert_eq!(result.status.success(), previously_failed, "{result:?}");
        assert_eq!(marker(&fixture, "pending").exists(), !previously_failed);
        assert_eq!(marker(&fixture, "first.good").exists(), previously_failed);
    }
}

/// The shipped policy leaves reviewer outages to the probe and its service monitor.
#[test]
fn review_probe_is_excluded_from_release_health_by_default() {
    for strictly_monitored in [false, true] {
        let fixture = first_cycle::known_good_fixture();
        fixture.checks(Some("success"));
        if strictly_monitored {
            let mut config: Value =
                serde_json::from_slice(&fs::read(&fixture.config).unwrap()).unwrap();
            config["non_release_health_units"] = json!([]);
            fs::write(&fixture.config, config.to_string()).unwrap();
        }
        write_executable(
            fixture.tools.join("systemctl"),
            r#"#!/bin/sh
set -eu
[ "$2" = "list-units" ] || exit 0
if [ "$(cat rust/source)" = "new" ]; then
    printf 'plangraph-review-probe.service loaded failed failed Scheduled review probe\n'
fi
"#,
        );
        let result = fixture.run();
        assert_eq!(result.status.success(), !strictly_monitored, "{result:?}");
        assert_eq!(marker(&fixture, "pending").exists(), strictly_monitored);
        assert_eq!(marker(&fixture, "first.good").exists(), !strictly_monitored);
    }
}

/// A healthy activation consumes the failed-cycle marker for that head.
#[test]
fn healthy_retry_clears_pending_failure() {
    let fixture = first_cycle::known_good_fixture();
    fixture.checks(Some("success"));
    let broken = fixture.home.join("broken");
    fs::write(&broken, "").unwrap();
    assert_eq!(fixture.run().status.code(), Some(1));
    assert!(marker(&fixture, "pending").is_file());
    fs::remove_file(broken).unwrap();

    let output = fixture.run();
    assert!(output.status.success(), "{output:?}");
    assert!(marker(&fixture, "first.good").is_file());
    assert!(!marker(&fixture, "pending").exists());
    assert!(!fixture.home.join("requests").exists());
}

/// The public clear command requires a reason and leaves a shared audit record.
#[test]
fn clear_bad_audits_both_marker_types_and_allows_a_fresh_cycle() {
    for suffix in ["bad", "pending"] {
        let fixture = first_cycle::known_good_fixture();
        fixture.checks(Some("success"));
        let config = fixture.home.join(".config/plangraph/host-sync.json");
        fs::create_dir_all(config.parent().unwrap()).unwrap();
        if suffix == "bad" {
            fs::write(config, fs::read(&fixture.config).unwrap()).unwrap();
        }
        fs::write(marker(&fixture, suffix), "failed health").unwrap();
        let request = marker(&fixture, "revert-requested");
        fs::write(&request, "pull request #19\n").unwrap();
        let clear = |head, reason| {
            let mut args = vec![
                "host-sync",
                "--clear-bad",
                fixture.repo.to_str().unwrap(),
                head,
                "--reason",
                reason,
            ];
            if suffix == "pending" {
                args.push(fixture.config.to_str().unwrap());
            }
            fixture.command(&args)
        };

        assert_eq!(clear(&fixture.tip, " ").status.code(), Some(2));
        assert_eq!(clear("../invalid", "verified").status.code(), Some(2));
        assert!(marker(&fixture, suffix).is_file());
        let output = clear(&fixture.tip, "verified the spawner recovered");
        assert!(output.status.success(), "{output:?}");
        assert!(!marker(&fixture, suffix).exists());
        assert_eq!(fs::read_to_string(request).unwrap(), "pull request #19\n");
        let audit: Vec<Value> = fs::read_dir(shared(&fixture))
            .unwrap()
            .map(Result::unwrap)
            .filter(|entry| entry.file_name().to_string_lossy().contains(".clear-"))
            .map(|entry| serde_json::from_slice(&fs::read(entry.path()).unwrap()).unwrap())
            .collect();
        assert_eq!(audit.len(), 1);
        assert_eq!(audit[0]["head"], fixture.tip);
        assert_eq!(audit[0]["markers"], json!([suffix]));
        assert_eq!(audit[0]["reason"], "verified the spawner recovered");

        fs::write(fixture.home.join("broken"), "").unwrap();
        assert_eq!(fixture.run().status.code(), Some(1));
        assert!(marker(&fixture, "pending").is_file());
        assert!(!marker(&fixture, "bad").exists());
        assert!(!fixture.home.join("requests").exists());
    }
}
/// Fence only the second failure of the same revision and request one revert.
#[test]
fn failed_health_restores_checkout_binary_and_unit_and_requests_one_revert() {
    let fixture = first_cycle::known_good_fixture();
    fixture.checks(Some("success"));
    let binary = fixture.home.join(".local/bin/fixture-bin");
    let unit = fixture.home.join(".config/systemd/user/fixture.service");
    fs::create_dir_all(binary.parent().unwrap()).unwrap();
    fs::create_dir_all(unit.parent().unwrap()).unwrap();
    let old_binary = "#!/bin/sh\n# previous release\nexit 0\n";
    write_executable(&binary, old_binary);
    fs::write(&unit, "old installed unit").unwrap();
    fs::write(fixture.home.join("broken"), "").unwrap();
    let other = shared(&fixture).join(format!("{}.pending", fixture.base));
    fs::write(&other, "old failure").unwrap();

    let failure = fixture.run();
    assert_eq!(failure.status.code(), Some(1), "{failure:?}");
    let error = String::from_utf8_lossy(&failure.stderr);
    assert!(
        error.contains("dry-run-spawn") && error.contains("fixture failure"),
        "{failure:?}"
    );
    assert_eq!(
        Fixture::git_at(&fixture.repo, &["rev-parse", "HEAD"]),
        fixture.base
    );
    assert_eq!(fs::read_to_string(binary).unwrap(), old_binary);
    assert_eq!(fs::read_to_string(unit).unwrap(), "old installed unit");
    assert!(!fixture.home.join("requests").exists());
    assert!(marker(&fixture, "pending").is_file());
    assert!(!marker(&fixture, "bad").exists());
    let retry = fixture.run();
    assert_eq!(retry.status.code(), Some(1), "{retry:?}");
    assert!(String::from_utf8_lossy(&retry.stderr).contains("fixture failure"));
    assert!(marker(&fixture, "bad").is_file());
    assert!(!marker(&fixture, "pending").exists());
    assert_eq!(fs::read_to_string(other).unwrap(), "old failure");
    let again = fixture.run();
    assert_eq!(again.status.code(), Some(1), "{again:?}");
    assert!(String::from_utf8_lossy(&again.stderr).contains("marked this release bad"));
    assert_eq!(
        fs::read_to_string(fixture.home.join("requests")).unwrap(),
        "revert\n"
    );
}
