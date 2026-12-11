use std::{fs, path::Path, process::Output};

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
