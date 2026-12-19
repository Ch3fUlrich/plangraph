//! `plangraph keeper --as ROLE`: profile resolution, refusals and the client's environment.
use plangraph_cli::site::config::SiteConfig;
use plangraph_cli::site::keeper_as::{absolute_file_args, plan};
use std::fs;
use std::path::Path;

fn strings(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

#[test]
fn relative_file_arguments_resolve_from_the_callers_directory() {
    let cwd = Path::new("/job/tmp");
    let out = absolute_file_args(
        &strings(&[
            "define",
            "--file",
            "rel.json",
            "--file=sub/x.json",
            "--file",
            "/abs.json",
            "--file",
            "-",
            "plain.json",
        ]),
        cwd,
    );
    assert_eq!(
        out,
        [
            "define",
            "--file",
            "/job/tmp/rel.json",
            "--file=/job/tmp/sub/x.json",
            "--file",
            "/abs.json",
            "--file",
            "-",
            "plain.json"
        ]
    );
}

fn world(private_token: bool) -> (tempfile::TempDir, SiteConfig) {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    fs::create_dir_all(p.join("checkout/src/plangraph/keeper")).unwrap();
    fs::write(p.join("checkout/src/plangraph/keeper/cli.py"), "").unwrap();
    fs::write(p.join("po.token"), "x\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if private_token {
            fs::Permissions::from_mode(0o600)
        } else {
            fs::Permissions::from_mode(0o644)
        };
        fs::set_permissions(p.join("po.token"), mode).unwrap();
    }
    #[cfg(not(unix))]
    let _ = private_token;
    let cfg = SiteConfig::parse(&format!(
        "[paths]\ncheckout = \"{}\"\n[keeper]\nurl = \"http://keeper.invalid:1\"\ntimeout_s = 60\n[keeper.profiles.plan-order]\ntoken_file = \"~/po.token\"\ntimeout_s = 120\n[keeper.profiles.other]\ntoken_file = \"~/po.token\"\nurl = \"http://other.invalid:2\"\n",
        p.join("checkout").display()
    ))
    .unwrap();
    (dir, cfg)
}

#[test]
fn a_profile_sets_url_token_file_pythonpath_and_timeout() {
    let (dir, cfg) = world(true);
    let home = dir.path();
    let inv = plan(
        home,
        &cfg,
        "plan-order",
        &strings(&["show", "K"]),
        Path::new("/x"),
    )
    .unwrap();
    assert_eq!(inv.program, "python3");
    assert_eq!(inv.args, ["-m", "plangraph.keeper.cli", "show", "K"]);
    assert_eq!(inv.cwd, home.join("checkout"));
    assert_eq!(inv.timeout.as_secs(), 120);
    let env: std::collections::BTreeMap<_, _> = inv.env.iter().cloned().collect();
    assert_eq!(env["PG_URL"], "http://keeper.invalid:1");
    assert_eq!(
        env["PG_TOKEN_FILE"],
        home.join("po.token").to_string_lossy()
    );
    assert_eq!(
        env["PYTHONPATH"],
        home.join("checkout/src").to_string_lossy()
    );
    let other = plan(home, &cfg, "other", &[], Path::new("/x")).unwrap();
    assert_eq!(other.timeout.as_secs(), 60);
    assert!(other
        .env
        .contains(&("PG_URL".into(), "http://other.invalid:2".into())));
}

/// Role-scoped previews resolve caller-relative files and run the native client with profile credentials.
#[test]
fn role_scoped_preview_routes_abbreviations_and_global_options() {
    let (dir, cfg) = world(true);
    assert!(dir
        .path()
        .join("checkout/src/plangraph/keeper/cli.py")
        .is_file());
    let cwd = dir.path().join("caller");
    let args = strings(&[
        "--conf=fixture",
        "--js",
        "define",
        "--ch",
        "--file=items.json",
    ]);
    let invocation = plan(dir.path(), &cfg, "plan-order", &args, &cwd).unwrap();
    assert_eq!(
        invocation.program,
        std::env::current_exe().unwrap().to_string_lossy()
    );
    assert_eq!(invocation.cwd, cwd);
    assert_eq!(
        invocation.args,
        [
            "keeper".into(),
            "define".into(),
            "--check".into(),
            format!("--file={}", cwd.join("items.json").display()),
            "--json".into()
        ]
    );
    assert!(invocation
        .env
        .contains(&("PG_URL".into(), "http://keeper.invalid:1".into())));
    assert_eq!(invocation.timeout.as_secs(), 120);
}

#[test]
fn refusals_name_the_missing_key_never_a_value() {
    let (dir, cfg) = world(true);
    let err = plan(dir.path(), &cfg, "nobody", &[], Path::new("/x")).unwrap_err();
    assert_eq!(
        err,
        "site config has no keeper.profiles.nobody (needs token_file)"
    );
    let mut no_url = cfg.clone();
    no_url.keeper.url = None;
    assert_eq!(
        plan(dir.path(), &no_url, "plan-order", &[], Path::new("/x")).unwrap_err(),
        "site config has no keeper.url"
    );
    fs::remove_file(dir.path().join("po.token")).unwrap();
    assert!(plan(dir.path(), &cfg, "plan-order", &[], Path::new("/x"))
        .unwrap_err()
        .starts_with("keeper.profiles.plan-order.token_file: token file missing"));
}

#[cfg(unix)]
#[test]
fn a_token_file_other_accounts_can_read_is_refused() {
    let (dir, cfg) = world(false);
    let err = plan(dir.path(), &cfg, "plan-order", &[], Path::new("/x")).unwrap_err();
    assert!(err.contains("readable by other accounts"), "{err}");
}

#[test]
fn an_inline_token_is_not_a_config_key() {
    let err = SiteConfig::parse("[keeper.profiles.r]\ntoken_file = \"/t\"\ntoken = \"abc\"\n")
        .unwrap_err();
    assert!(
        err.starts_with("site config invalid: unknown field `token`"),
        "{err}"
    );
    assert!(!err.contains("abc"));
}

#[cfg(unix)]
#[test]
fn the_cli_runs_the_client_in_the_checkout_and_passes_its_exit_code() {
    let (dir, _) = world(true);
    let p = dir.path();
    let fake = p.join("fake-python");
    pg_worker_core::executable_test_support::write_executable(
        &fake,
        "#!/bin/sh\necho \"cwd=$(pwd) url=$PG_URL args=$*\"\nexit 7\n",
    );
    fs::write(
        p.join("site.toml"),
        format!(
            "[paths]\ncheckout = \"{}\"\n[keeper]\nurl = \"http://keeper.invalid:1\"\npython = \"{}\"\n[keeper.profiles.plan-order]\ntoken_file = \"~/po.token\"\n",
            p.join("checkout").display(),
            fake.display()
        ),
    )
    .unwrap();
    fs::create_dir_all(p.join("caller")).unwrap();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_plangraph"))
        .args([
            "keeper",
            "--as",
            "plan-order",
            "define",
            "--file",
            "rel.json",
        ])
        .current_dir(p.join("caller"))
        .env("HOME", p)
        .env("XDG_STATE_HOME", p.join("state"))
        .env("PLANGRAPH_SITE_CONFIG", p.join("site.toml"))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(7));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let checkout = fs::canonicalize(p.join("checkout")).unwrap();
    assert!(
        stdout.contains(&format!("cwd={}", checkout.display())),
        "{stdout}"
    );
    assert!(stdout.contains("url=http://keeper.invalid:1"), "{stdout}");
    assert!(
        stdout.contains(&format!(
            "args=-m plangraph.keeper.cli define --file {}",
            p.join("caller/rel.json").display()
        )),
        "{stdout}"
    );
    let log = fs::read_to_string(p.join("state/plangraph/site-commands.jsonl")).unwrap();
    assert!(
        log.contains("\"role\":\"plan-order\"") && log.contains("\"exit\":7"),
        "{log}"
    );
}

// A missing pg global-option argument must reach argparse, not the preview router.
#[test]
fn a_missing_config_value_does_not_dispatch_to_the_native_preview() {
    let (dir, cfg) = world(true);
    let options = strings(&[
        "--config",
        "--json",
        "define",
        "--check",
        "--file",
        "fixture.json",
    ]);
    let invocation = plan(
        dir.path(),
        &cfg,
        "plan-order",
        &options,
        Path::new("/caller"),
    )
    .unwrap();
    assert!(invocation
        .args
        .windows(2)
        .any(|pair| pair == ["--config", "--json"]));
    assert_ne!(
        invocation.program,
        std::env::current_exe().unwrap().to_string_lossy()
    );
}
