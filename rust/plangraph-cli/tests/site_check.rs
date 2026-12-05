//! `plangraph doctor site`: unmanaged executables in the site directories fail the check;
//! receipted release binaries, links into the product checkout and allowed tools pass.
#![cfg(unix)]
use plangraph_cli::site::check::{scan, summary, Kind};
use plangraph_cli::site::config::SiteConfig;
use sha2::{Digest, Sha256};
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::Path;
use std::process::Command;

fn write(path: &Path, text: &str, mode: u32) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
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
    write(&bin.join("plangraph"), "release bytes", 0o755);
    write(&bin.join("pg-spawnd"), "edited bytes", 0o755);
    write(&bin.join("fleet-tick"), "#!/bin/bash\necho tick\n", 0o755);
    write(&bin.join("lost-exec"), "#!/bin/sh\necho\n", 0o644);
    write(&bin.join("tool.bak-1"), "old", 0o755);
    write(&bin.join("uv"), "\x7fELF", 0o755);
    write(&bin.join("helper"), "\x7fELF", 0o755);
    write(&bin.join("notes.txt"), "not executable", 0o644);
    write(&home.join("code/product/tools/run"), "#!/bin/sh\n", 0o755);
    write(
        &home.join("data/bin/digest"),
        "#!/usr/bin/env python3\n",
        0o755,
    );
    symlink(home.join("code/product/tools/run"), bin.join("product-run")).unwrap();
    symlink(home.join("data/bin/digest"), bin.join("digest")).unwrap();
    write(&home.join("handoffs/kit/ws-test.sh"), "echo\n", 0o644);
    write(&home.join("handoffs/kit/deep/too-deep.sh"), "echo\n", 0o755);
    write(&home.join("handoffs/copy-wt/run.sh"), "echo\n", 0o755);
    fs::create_dir_all(home.join("handoffs/copy-wt/.git")).unwrap();
    let state = home.join("state");
    let sha = |s: &str| format!("{:x}", Sha256::digest(s.as_bytes()));
    write(
        &state.join("release-built-tree.json"),
        &serde_json::json!({"schema": 2, "build_head": "h", "rust_tree": "t", "binaries": {
            "plangraph": {"sha256": sha("release bytes"), "release_stamp": "s"},
            "pg-spawnd": {"sha256": sha("release bytes"), "release_stamp": "s"}}})
        .to_string(),
        0o600,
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
        0o600,
    );
    write(&home.join(".local/bin/a.sh"), "echo\n", 0o755);
    write(&home.join(".local/bin/b.sh"), "echo\n", 0o755);
    write(&home.join(".local/bin/c.sh"), "echo\n", 0o755);
    let out = doctor(home);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(1), "{stdout}");
    assert_eq!(
        stdout,
        "UNMANAGED script ~/.local/bin/a.sh\nUNMANAGED script ~/.local/bin/b.sh\n... +1 more\nsite-check: unmanaged=3 (script=3) installed=0 allowed=0 dirs=1 missing_dirs=0\n"
    );
    for name in ["a.sh", "b.sh", "c.sh"] {
        fs::remove_file(home.join(".local/bin").join(name)).unwrap();
    }
    let clean = doctor(home);
    assert_eq!(clean.status.code(), Some(0));
    let log = fs::read_to_string(home.join("xdg/plangraph/site-commands.jsonl")).unwrap();
    assert_eq!(log.lines().count(), 2);
    assert!(log.contains("\"command\":\"doctor-site\""));
}
