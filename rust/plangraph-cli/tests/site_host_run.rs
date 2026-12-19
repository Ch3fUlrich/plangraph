//! `plangraph host-run`: the remote script, argument parsing, and end-to-end runs through a
//! local registry host and through an SSH route (a PATH `ssh` that runs the command here).
use plangraph_cli::site::config::HostRun;
use plangraph_cli::site::host_run::{parse, run_name, script, sh_quote, Plan};
use std::path::Path;

fn strings(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

#[test]
fn parse_takes_an_optional_host_then_checkout_and_commands() {
    let r = parse(&strings(&["--host", "ws", "/c", "cargo test", "ls"])).unwrap();
    assert_eq!(r.host.as_deref(), Some("ws"));
    assert_eq!(r.checkout, Path::new("/c"));
    assert_eq!(r.commands, ["cargo test", "ls"]);
    assert!(parse(&strings(&["/c"])).is_err());
    assert!(parse(&strings(&["--host", "ws"])).is_err());
    assert!(parse(&strings(&["--bogus", "/c", "x"])).is_err());
}

#[test]
fn run_name_keeps_safe_characters_only() {
    assert_eq!(run_name(Path::new("/w/agent-1.x")), "agent-1.x");
    assert_eq!(run_name(Path::new("/w/a b$c")), "a-b-c");
    assert_eq!(run_name(Path::new("/")), "checkout");
}

#[test]
fn quoting_survives_single_quotes() {
    assert_eq!(sh_quote("it's"), r"'it'\''s'");
}

#[test]
fn script_fetches_the_bundle_runs_each_command_and_counts_failures() {
    let commands = strings(&["cargo test -p x", "echo 'hi'"]);
    let text = script(
        &HostRun::default(),
        &Plan {
            root: "/srv/main",
            name: "wt",
            git_ref: "refs/host-run/wt",
            bundle: Some("/tmp/b.bundle"),
            commands: &commands,
            full_output: false,
        },
    )
    .unwrap();
    for needle in [
        "cd '/srv/main'\ngit fetch -q 'origin' 'main'\n",
        "git fetch -q '/tmp/b.bundle' +HEAD:'refs/host-run/wt'\n",
        "W=\"$HOME/.cache/plangraph/host-run-wt\"\n",
        "plangraph work-root --attach '/srv/main' \"$W\" 'refs/host-run/wt'\n",
        "PATH=\"$HOME/.cargo/bin:$PATH\" plangraph work-root --detach '/srv/main' \"$W\"",
        "export CARGO_TARGET_DIR=\"$HOME/.cache/plangraph/cargo-target\" PATH=\"$HOME/.cargo/bin:$PATH\"\n",
        "echo '== cargo test -p x'\nplangraph host-run --build-step 16 'cargo test -p x' >\"$L\" 2>&1 3<&0 </dev/null\n",
        "tail -n 45 \"$L\"\n",
        "echo '== echo '\\''hi'\\'''\n",
        "rm -f '/tmp/b.bundle'\n",
        "git -C '/srv/main' update-ref -d 'refs/host-run/wt'\n",
        "echo \"host-run done commands=2 failed=$fails\"\n[ \"$fails\" = 0 ]\n",
    ] {
        assert!(text.contains(needle), "missing {needle:?} in\n{text}");
    }
}

#[test]
fn script_refuses_config_values_that_escape_quotes() {
    let commands = strings(&["true"]);
    let plan = Plan {
        root: "/r",
        name: "n",
        git_ref: "abc",
        bundle: None,
        commands: &commands,
        full_output: false,
    };
    for bad in ["$(id)", "a\"b", "a`b`"] {
        let cfg = HostRun {
            target_dir: bad.into(),
            ..HostRun::default()
        };
        assert!(script(&cfg, &plan)
            .unwrap_err()
            .contains("host_run.target_dir"));
    }
    let cfg = HostRun {
        base: "main".into(),
        ..HostRun::default()
    };
    assert!(script(&cfg, &plan).unwrap_err().contains("host_run.base"));
}

#[cfg(unix)]
#[path = "site_host_run/e2e.rs"]
mod e2e;

#[test]
fn sandbox_refuses_host_run_before_loading_site_configuration() {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_plangraph"))
        .args(["host-run", "--host", "worker", "/checkout", "true"])
        .env("CODEX_SANDBOX", "seatbelt")
        .env_remove("HOME")
        .env_remove("USERPROFILE")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "host-run: inside the Codex sandbox. Use the orchestrator or a worker-placed run.\n"
    );
}
