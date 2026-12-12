//! `plangraph doctor site`: unmanaged executables in the site directories fail the check;
//! receipted release binaries, links into the product checkout and allowed tools pass.
#![cfg(unix)]
use pg_worker_core::executable_test_support::write_executable;
use plangraph_cli::site::check::{scan, summary, Kind};
use plangraph_cli::site::config::SiteConfig;
use sha2::{Digest, Sha256};
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::Path;
use std::process::Command;

/// Product command failures emit one redacted telemetry row and one routing alert each.
#[test]
fn kit_replacement_failures_share_the_routing_outbox() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_plangraph"))
            .args(args)
            .env("HOME", dir.path())
            .env("XDG_STATE_HOME", &state)
            .output()
            .unwrap()
    };
    let train = run(&["land-train", "check"]);
    assert_eq!(train.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&train.stderr).contains("missing --repo"));
    for args in [
        &["review", "--repo"],
        &["host-sync", "--invalid-fixture-argument"],
    ] {
        assert_eq!(run(args).status.code(), Some(2), "{args:?}");
    }
    assert!(run(&["review", "--help"]).status.success());
    let state = state.join("plangraph");
    let log = fs::read_to_string(state.join("site-commands.jsonl")).unwrap();
    let expected = ["land-train-check", "review", "host-sync", "review"];
    let commands: Vec<_> = log
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .collect();
    assert_eq!(commands.len(), expected.len());
    for (row, command) in commands.iter().zip(expected) {
        assert_eq!(row["command"], command);
    }
    let mut alerts = Vec::new();
    for entry in fs::read_dir(state.join("watchdog/outbox")).unwrap() {
        let raw = fs::read_to_string(entry.unwrap().path()).unwrap();
        assert!(!raw.contains("--invalid-fixture-argument"));
        let event: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(event["recipient"], "routing");
        alerts.push((
            event["command"].as_str().unwrap().to_owned(),
            event["exit"].as_i64().unwrap(),
        ));
    }
    alerts.sort();
    assert_eq!(
        alerts,
        [
            ("host-sync".to_owned(), 2),
            ("land-train-check".to_owned(), 3),
            ("review".to_owned(), 2),
        ]
    );
}

/// A non-executable file (mode 0644).
fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o644)).unwrap();
}

/// An executable fixture, published by the shared writer.
fn write_exec(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    write_executable(path, text);
}

fn config(home: &Path) -> SiteConfig {
    SiteConfig::parse(&format!(
        "[paths]\ncheckout = \"~/code/product\"\n[site_check]\nallow = [\"uv\"]\ndirs = [{{ path = \"~/.local/bin\" }}, {{ path = \"~/handoffs\", depth = 2 }}, {{ path = \"{}\" }}]\n",
        home.join("absent").display()
    ))
    .unwrap()
}

/// A home with one of every case; returns the state dir holding the release receipt.
fn home_fixture(home: &Path) -> std::path::PathBuf {
    let bin = home.join(".local/bin");
    write_exec(&bin.join("plangraph"), "release bytes");
    write_exec(&bin.join("pg-spawnd"), "edited bytes");
    write_exec(&bin.join("fleet-tick"), "#!/bin/bash\necho tick\n");
    write(&bin.join("lost-exec"), "#!/bin/sh\necho\n");
    write_exec(&bin.join("tool.bak-1"), "old");
    write_exec(&bin.join("uv"), "\x7fELF");
    write_exec(&bin.join("helper"), "\x7fELF");
    write(&bin.join("notes.txt"), "not executable");
    write_exec(&home.join("code/product/tools/run"), "#!/bin/sh\n");
    write_exec(&home.join("data/bin/digest"), "#!/usr/bin/env python3\n");
    symlink(home.join("code/product/tools/run"), bin.join("product-run")).unwrap();
    symlink(home.join("data/bin/digest"), bin.join("digest")).unwrap();
    write(&home.join("handoffs/kit/ws-test.sh"), "echo\n");
    write_exec(&home.join("handoffs/kit/deep/too-deep.sh"), "echo\n");
    write_exec(&home.join("handoffs/copy-wt/run.sh"), "echo\n");
    fs::create_dir_all(home.join("handoffs/copy-wt/.git")).unwrap();
    let state = home.join("state");
    let sha = |s: &str| format!("{:x}", Sha256::digest(s.as_bytes()));
    write(
        &state.join("release-built-tree.json"),
        &serde_json::json!({"schema": 2, "build_head": "h", "rust_tree": "t", "binaries": {
            "plangraph": {"sha256": sha("release bytes"), "release_stamp": "s"},
            "pg-spawnd": {"sha256": sha("release bytes"), "release_stamp": "s"}}})
        .to_string(),
    );
    state
}

#[test]
fn every_case_is_classified() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let state = home_fixture(home);
    let report = scan(home, &config(home), &state);
    let found: Vec<(String, Kind)> = report
        .findings
        .iter()
        .map(|f| (f.shown.clone(), f.kind))
        .collect();
    assert_eq!(
        found,
        [
            ("~/.local/bin/digest".to_owned(), Kind::Link),
            ("~/.local/bin/fleet-tick".to_owned(), Kind::Script),
            ("~/.local/bin/helper".to_owned(), Kind::Binary),
            ("~/.local/bin/lost-exec".to_owned(), Kind::Script),
            ("~/.local/bin/pg-spawnd".to_owned(), Kind::Modified),
            ("~/.local/bin/tool.bak-1".to_owned(), Kind::Backup),
            ("~/handoffs/kit/ws-test.sh".to_owned(), Kind::Script),
        ]
    );
    assert_eq!(
        (
            report.installed,
            report.allowed,
            report.dirs,
            report.missing_dirs
        ),
        (2, 1, 2, 1)
    );
    assert_eq!(
        summary(&report),
        "site-check: unmanaged=7 (script=3 binary=1 link=1 backup=1 modified=1) installed=2 allowed=1 dirs=2 missing_dirs=1"
    );
}

fn doctor(home: &Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_plangraph"))
        .args(["doctor", "site", "--limit", "2"])
        .env("HOME", home)
        .env("XDG_STATE_HOME", home.join("xdg"))
        .env("PLANGRAPH_SITE_CONFIG", home.join("site.toml"))
        .output()
        .unwrap()
}

#[test]
fn the_cli_fails_on_findings_and_passes_a_clean_home() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    write(
        &home.join("site.toml"),
        "[site_check]\ndirs = [{ path = \"~/.local/bin\" }]\n",
    );
    write_exec(&home.join(".local/bin/a.sh"), "echo\n");
    write_exec(&home.join(".local/bin/b.sh"), "echo\n");
    write_exec(&home.join(".local/bin/c.sh"), "echo\n");
    let out = doctor(home);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(1), "{stdout}");
    assert_eq!(
        stdout,
        "UNMANAGED script ~/.local/bin/a.sh\nUNMANAGED script ~/.local/bin/b.sh\n... +1 more\nsite-check: unmanaged=3 (script=3) installed=0 allowed=0 dirs=1 missing_dirs=0\nRUST-BUILD rust-build .config/plangraph/rust-build.env drift manifest\n"
    );
    for name in ["a.sh", "b.sh", "c.sh"] {
        fs::remove_file(home.join(".local/bin").join(name)).unwrap();
    }
    // A host that never ran `setup apply` has no Rust build settings; the first run named the drift.
    let (code, _) = plangraph_cli::setup::run_selected(
        home,
        plangraph_cli::setup::MANIFEST,
        plangraph_cli::setup::Mode::Apply,
        Some("rust-build"),
    );
    assert_eq!(code, 0);
    let clean = doctor(home);
    assert_eq!(clean.status.code(), Some(0));
    let log = fs::read_to_string(home.join("xdg/plangraph/site-commands.jsonl")).unwrap();
    assert_eq!(log.lines().count(), 2);
    assert!(log.contains("\"command\":\"doctor-site\""));
}

#[test]
fn site_check_reads_schema_1_and_schema_2_receipts() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path();
    let sha1 = "a".repeat(64);
    let sha2 = "b".repeat(64);
    write(
        &state.join("release-built-tree.json"),
        &serde_json::json!({
            "schema": 1, "build_head": "h", "rust_tree": "t",
            "binaries": {"plangraph": sha1}
        })
        .to_string(),
    );
    write(
        &state.join("release-keeper-built-tree.json"),
        &serde_json::json!({
            "schema": 2, "build_head": "h", "rust_tree": "t",
            "binaries": {"pg-keeper-backup": {"sha256": sha2, "release_stamp": "s"}}
        })
        .to_string(),
    );
    let found = plangraph_cli::site::check::receipted(state);
    assert_eq!(
        found.get("plangraph").map(String::as_str),
        Some(sha1.as_str())
    );
    assert_eq!(
        found.get("pg-keeper-backup").map(String::as_str),
        Some(sha2.as_str())
    );
}
