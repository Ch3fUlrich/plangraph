use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

/// Read the production fleet result from the fixture registry.
pub(super) fn read_fleet(home: &Path, roster: &Path) -> serde_json::Value {
    let output = Command::new(env!("CARGO_BIN_EXE_plangraph"))
        .env_clear()
        .env("HOME", home)
        .env("PATH", "/usr/bin:/bin")
        .args(["host-sync", "--release-receipts"])
        .arg(roster)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

/// A bare checkout advance and a failed projection keep the earlier activation.
/// A successful sync covers the new revision even when the original build was reused.
pub(super) fn verify_activation(
    home: &Path,
    roster: &Path,
    stamp: &Path,
    install: &impl Fn(&[&str]) -> Output,
    build: &str,
    current: &str,
) {
    let receipt = stamp.with_extension("json");
    let mut legacy: serde_json::Value =
        serde_json::from_slice(&fs::read(&receipt).unwrap()).unwrap();
    legacy.as_object_mut().unwrap().remove("activated_head");
    fs::write(&receipt, legacy.to_string()).unwrap();
    let read_revision = || read_fleet(home, roster)["fixture-current"]["revision"].clone();
    assert_eq!(read_revision(), build);

    let registry = home.join(".config/plangraph/hosts.json");
    let valid = fs::read(&registry).unwrap();
    fs::write(
        &registry,
        r#"{"hosts":[{"id":"local","transport":"local"},{"id":"a.b","os":"linux","transport":"ssh","repos":{"plangraph":{"root":"/srv/repo"}}}]}"#,
    )
    .unwrap();
    let failed = install(&[]);
    assert!(!failed.status.success(), "{failed:?}");
    let diagnostic = [failed.stdout, failed.stderr].concat();
    let diagnostic = String::from_utf8_lossy(&diagnostic);
    assert!(
        diagnostic.lines().any(|line| line.contains("FAIL")
            && line.contains("hosts[1].id")
            && line.contains("a.b")),
        "{diagnostic}"
    );
    assert_eq!(read_revision(), build);
    fs::write(&registry, valid).unwrap();

    let activated = install(&[]);
    assert!(activated.status.success(), "{activated:?}");
    assert!(String::from_utf8_lossy(&activated.stdout).contains("SAME"));
    assert_eq!(read_revision(), current);
}

/// Exercise a concurrent ref advance and a persistent fetch refusal through the CLI.
pub(super) fn verify(
    home: &Path,
    tools: &Path,
    git: &impl Fn(&[&str]) -> String,
    run_mode: &impl Fn(&str, &[&str]) -> Output,
    base: &str,
    tip: &str,
    release: &serde_json::Value,
) {
    git(&["branch", "-M", "main"]);
    git(&["reset", "--hard", base]);
    git(&["update-ref", "refs/remotes/origin/main", base]);
    fs::write(home.join("tip"), tip).unwrap();
    pg_worker_core::executable_test_support::write_executable(
        tools.join("git"),
        r#"#!/bin/sh
set -eu
if [ "$1" = fetch ]; then
  printf 'fetch\n' >> "$HOME/fetches"
  if [ -e "$HOME/fail" ]; then
    echo 'fixture transport failure' >&2
    exit 1
  fi
  if [ "$(/usr/bin/git rev-parse refs/remotes/origin/main)" != "$(cat "$HOME/tip")" ]; then
    /usr/bin/git update-ref refs/remotes/origin/main "$(cat "$HOME/tip")"
    echo 'error: cannot lock ref refs/remotes/origin/main: is at new but expected old' >&2
    exit 1
  fi
  exit 0
fi
exec /usr/bin/git "$@"
"#,
    );
    git(&["reset", "--keep", base]);
    let activation_stamp = home.join(".config/plangraph/hosts.json");
    let valid = fs::read(&activation_stamp).unwrap();
    fs::write(&activation_stamp, "{").unwrap();
    let failed = run_mode("--refresh-main", &[]);
    assert_eq!(failed.status.code(), Some(1), "{failed:?}");
    assert_eq!(git(&["rev-parse", "HEAD"]), base);
    fs::write(&activation_stamp, valid).unwrap();
    let output = run_mode("--refresh-main", &[]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(git(&["rev-parse", "HEAD"]), tip);
    let release_tree = release["rust_tree"].as_str().unwrap();
    assert!(String::from_utf8_lossy(&output.stdout)
        .lines()
        .any(|line| line == format!("at {tip} installed {release_tree}")));

    fs::write(home.join("fail"), "").unwrap();
    fs::write(home.join("fetches"), "").unwrap();
    let failed = run_mode("--refresh-main", &[]);
    assert_eq!(failed.status.code(), Some(1), "{failed:?}");
    assert!(String::from_utf8_lossy(&failed.stderr).contains("fixture transport failure"));
    assert_eq!(
        fs::read_to_string(home.join("fetches"))
            .unwrap()
            .lines()
            .count(),
        3
    );
    assert!(!String::from_utf8_lossy(&failed.stdout).contains(" installed "));
}
