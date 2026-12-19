//! Exercise the host-run CLI through real Git worktrees and a fixture SSH transport.

use serde_json::json;
use std::fs;
use std::path::Path;
use std::process::Command;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn host(id: &str, transport: &str, root: &Path, state: &Path) -> serde_json::Value {
    json!({"id": id, "class": "worker", "aliases": [], "transport": transport,
        "ssh_target": if transport == "ssh" { Some("fake-host") } else { None },
        "os": "linux", "state_dir": state.to_str().unwrap(),
        "caps": {"max_runs": 1, "max_writers": 1, "max_seats": 1, "max_sessions": 1, "mem_floor_mb": 1},
        "warmup": {"warmup_s": 1, "ramp_mb": {}}, "session_mb": 1, "roles": [],
        "repos": {"plangraph": {"root": root.to_str().unwrap(), "worktrees_root": state.to_str().unwrap(),
            "remote": "example", "import_roots": [], "cache_env": {}}}})
}

/// origin (bare) <- remote main checkout; local checkout with one commit not on origin/main.
struct World {
    dir: tempfile::TempDir,
}

impl World {
    fn new() -> World {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let origin = p.join("origin.git");
        let seed = p.join("seed");
        fs::create_dir_all(&seed).unwrap();
        git(
            p,
            &[
                "init",
                "-q",
                "--bare",
                "-b",
                "main",
                origin.to_str().unwrap(),
            ],
        );
        git(&seed, &["init", "-q", "-b", "main"]);
        fs::write(seed.join("a.txt"), "base\n").unwrap();
        git(&seed, &["add", "a.txt"]);
        git(&seed, &["commit", "-q", "-m", "base"]);
        git(&seed, &["push", "-q", origin.to_str().unwrap(), "main"]);
        git(p, &["clone", "-q", origin.to_str().unwrap(), "remote-main"]);
        git(p, &["clone", "-q", origin.to_str().unwrap(), "local wt"]);
        let state = p.join("state");
        fs::create_dir_all(&state).unwrap();
        let registry = json!({"version": 1, "self": "here", "hosts": [
            host("here", "local", &p.join("remote-main"), &state),
            host("far", "ssh", &p.join("remote-main"), &state)]});
        fs::write(p.join("hosts.json"), registry.to_string()).unwrap();
        let bin = p.join("bin");
        fs::create_dir_all(&bin).unwrap();
        std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_plangraph"), bin.join("plangraph")).unwrap();
        // ssh joins its remote words into one command line for the remote shell.
        pg_worker_core::executable_test_support::write_executable(
            bin.join("ssh"),
            "#!/bin/sh\nwhile [ \"$1\" != -- ]; do shift; done\nshift 2\nexec sh -c \"$*\"\n",
        );
        fs::write(
            p.join("site.toml"),
            format!(
                "[paths]\nhosts = \"{}\"\n[host_run]\nhost = \"here\"\nwork_dir = \"{}\"\ntarget_dir = \"{}\"\npath_prepend = []\n",
                p.join("hosts.json").display(),
                p.join("work").display(),
                p.join("target").display()
            ),
        )
        .unwrap();
        World { dir }
    }

    fn local(&self) -> std::path::PathBuf {
        self.dir.path().join("local wt")
    }

    fn run(&self, args: &[&str]) -> std::process::Output {
        self.command(args).output().unwrap()
    }

    /// Build an isolated client using the fixture registry and transport.
    fn command(&self, args: &[&str]) -> Command {
        let p = self.dir.path();
        let path = format!(
            "{}:{}",
            p.join("bin").display(),
            std::env::var("PATH").unwrap()
        );
        let mut command = Command::new(env!("CARGO_BIN_EXE_plangraph"));
        command
            .arg("host-run")
            .args(args)
            .env("HOME", p)
            .env("XDG_STATE_HOME", p.join("xdg-state"))
            .env("PLANGRAPH_SITE_CONFIG", p.join("site.toml"))
            .env("PATH", path)
            .env_remove("CODEX_SANDBOX")
            .env_remove("CODEX_THREAD_ID")
            .env_remove("CODEX_SESSION_ID");
        command
    }
}

#[cfg(target_os = "linux")]
#[path = "disconnect.rs"]
mod disconnect;

#[test]
fn an_unpushed_head_travels_as_a_bundle_and_failures_set_the_exit() {
    let w = World::new();
    fs::write(w.local().join("a.txt"), "changed\n").unwrap();
    git(&w.local(), &["commit", "-q", "-am", "local change"]);
    let local = w.local();
    let print_worktree = "printf 'worktree=%s\\n' \"${PWD##*/}\"";
    let out = w.run(&[
        local.to_str().unwrap(),
        "cat a.txt",
        print_worktree,
        "exit 3",
    ]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(1),
        "{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.contains("host-run HEAD ") && stdout.contains(" local change"),
        "{stdout}"
    );
    assert!(
        stdout.contains("== cat a.txt\nchanged\n== rc=0\n"),
        "{stdout}"
    );
    assert!(stdout.contains("== exit 3\n== rc=3\n"), "{stdout}");
    assert!(
        stdout.contains("host-run done commands=3 failed=1"),
        "{stdout}"
    );
    let first = stdout
        .lines()
        .find_map(|line| line.strip_prefix("worktree="))
        .unwrap();
    let next = w.run(&[local.to_str().unwrap(), print_worktree]);
    assert!(next.status.success(), "{:?}", next);
    let next_stdout = String::from_utf8_lossy(&next.stdout);
    let second = next_stdout
        .lines()
        .find_map(|line| line.strip_prefix("worktree="))
        .unwrap();
    assert_ne!(first, second, "each invocation must own its worktree");
    for name in [first, second] {
        assert!(!w.dir.path().join("work").join(name).exists());
    }
    assert!(git(
        &w.dir.path().join("remote-main"),
        &["for-each-ref", "refs/host-run"]
    )
    .trim()
    .is_empty());
    let log =
        fs::read_to_string(w.dir.path().join("xdg-state/plangraph/site-commands.jsonl")).unwrap();
    assert!(
        log.contains("\"command\":\"host-run\"") && log.contains("\"bundled\":true"),
        "{log}"
    );
    let outbox = w.dir.path().join("xdg-state/plangraph/watchdog/outbox");
    let alerts: Vec<_> = fs::read_dir(outbox).unwrap().collect();
    assert_eq!(alerts.len(), 1, "the successful retry emits no alert");
    let raw = fs::read_to_string(alerts.into_iter().next().unwrap().unwrap().path()).unwrap();
    let event: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(event["rule"], "site-command-failed");
    assert_eq!(event["recipient"], "routing");
    assert_eq!(event["command"], "host-run");
    assert_eq!(event["exit"], 1);
    assert_eq!(event["head"], git(&local, &["rev-parse", "HEAD"]));
    assert!(!raw.contains("exit 3"), "command arguments must stay local");
}

/// A keyed remote run keeps earlier diagnostics and removes its disposable bundle ref.
#[test]
fn keyed_remote_run_preserves_output_and_cleans_its_ref() {
    let w = World::new();
    let local = w.local();
    fs::write(local.join("a.txt"), "local edit\n").unwrap();
    git(&local, &["commit", "-q", "-am", "local edit"]);
    let command = "printf 'first diagnostic\\n'; yes progress | head -n 60; git rev-parse HEAD";
    let result = w.run(&[
        "--host",
        "far",
        "--run-key",
        "run-fixture",
        "--full-output",
        local.to_str().unwrap(),
        command,
    ]);
    let stdout = String::from_utf8_lossy(&result.stdout);
    assert!(
        result.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(
        stdout.lines().any(|line| line == "first diagnostic"),
        "{stdout}"
    );
    let head = git(&local, &["rev-parse", "HEAD"]);
    assert!(stdout.lines().any(|line| line == head.trim()), "{stdout}");
    let refs = git(
        &w.dir.path().join("remote-main"),
        &["for-each-ref", "refs/host-run"],
    );
    assert!(refs.trim().is_empty(), "{refs}");
}

#[test]
fn a_pushed_head_runs_without_a_bundle_over_ssh() {
    let w = World::new();
    let local = w.local();
    let out = w.run(&["--host", "far", local.to_str().unwrap(), "cat a.txt"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(stdout.contains("== cat a.txt\nbase\n== rc=0\n"), "{stdout}");
    let log =
        fs::read_to_string(w.dir.path().join("xdg-state/plangraph/site-commands.jsonl")).unwrap();
    assert!(
        log.contains("\"host\":\"far\"") && log.contains("\"bundled\":false"),
        "{log}"
    );
}

#[test]
fn the_profile_names_the_checkout_by_origin_and_the_python_environment() {
    let w = World::new();
    let p = w.dir.path();
    // The registry's one repository is not the clone this head came from; the profile names it.
    git(
        p,
        &[
            "clone",
            "-q",
            p.join("origin.git").to_str().unwrap(),
            "profiled",
        ],
    );
    let product = p.join("product");
    fs::create_dir_all(product.join("configuration/hosts")).unwrap();
    fs::write(
        product.join("configuration/hosts/here.toml"),
        format!(
            "host = \"here\"\npython_env = \"~/venv\"\n[checkouts]\norigin = \"~/profiled\"\n\n[[drives]]\npath = \"{work}\"\nroles = [\"build\"]\norder = 1\n",
            work = p.join("drive").display(),
        ),
    )
    .unwrap();
    let site = fs::read_to_string(p.join("site.toml")).unwrap();
    fs::write(
        p.join("site.toml"),
        site.replacen(
            "[paths]",
            &format!("[paths]\ncheckout = \"{}\"", product.display()),
            1,
        ),
    )
    .unwrap();
    fs::create_dir_all(p.join("drive")).unwrap();
    let local = w.local();
    let out = w.run(&[
        local.to_str().unwrap(),
        "git rev-parse --path-format=absolute --git-common-dir",
        "echo $PATH | cut -d: -f1",
        "echo $CARGO_TARGET_DIR",
    ]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let profiled = fs::canonicalize(p.join("profiled")).unwrap();
    assert!(
        stdout.contains(&format!("{}/.git\n", profiled.display())),
        "{stdout}"
    );
    assert!(
        stdout.contains(&format!("{}/bin\n", p.join("venv").display())),
        "{stdout}"
    );
    assert!(
        stdout.contains(&format!(
            "{}/plangraph/cargo-target\n",
            p.join("drive").display()
        )),
        "{stdout}"
    );
}

fn profile_world(rule: &str) -> World {
    let w = World::new();
    let p = w.dir.path();
    for name in ["drive-a", "drive-b"] {
        fs::create_dir_all(p.join(name)).unwrap();
    }
    let product = p.join("product");
    fs::create_dir_all(product.join("configuration/hosts")).unwrap();
    fs::write(
        product.join("configuration/hosts/here.toml"),
        format!(
            "host = \"here\"\n[selection]\nbuild = \"{rule}\"\n[[drives]]\npath = \"{a}\"\nroles = [\"build\"]\norder = 1\n[[drives]]\npath = \"{b}\"\nroles = [\"build\"]\norder = 2\nmin_free_gb = 100000\n",
            a = p.join("drive-a").display(),
            b = p.join("drive-b").display(),
        ),
    )
    .unwrap();
    let site = fs::read_to_string(p.join("site.toml")).unwrap();
    fs::write(
        p.join("site.toml"),
        site.replacen(
            "[paths]",
            &format!("[paths]\ncheckout = \"{}\"", product.display()),
            1,
        ),
    )
    .unwrap();
    w
}

#[test]
fn the_profile_rule_picks_the_build_drive_by_free_space_on_the_host() {
    // The second drive demands more room than any disk has, so it is never eligible.
    let w = profile_world("round-robin");
    let local = w.local();
    for _ in 0..2 {
        let out = w.run(&[
            local.to_str().unwrap(),
            "echo $CARGO_TARGET_DIR; echo $PLANGRAPH_CARGO_TARGET_DIR",
        ]);
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success(), "{stdout}");
        assert!(
            stdout
                .matches(&format!(
                    "{}/plangraph/cargo-target\n",
                    w.dir.path().join("drive-a").display()
                ))
                .count()
                >= 2,
            "{stdout}"
        );
    }
    let pinned = profile_world("pinned");
    let missing = pinned.dir.path().join("drive-a");
    fs::remove_dir_all(&missing).unwrap();
    let local = pinned.local();
    let out = pinned.run(&[local.to_str().unwrap(), "true"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("no build drive with room"));
}

#[test]
fn an_unknown_host_is_named_and_exits_2() {
    let w = World::new();
    let local = w.local();
    let out = w.run(&["--host", "nowhere", local.to_str().unwrap(), "true"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("host nowhere is not in the host registry")
    );
}

#[cfg(target_os = "linux")]
#[path = "work_root.rs"]
mod work_root;
