#![cfg(unix)]

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

fn git(root: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture")
        .env("GIT_COMMITTER_NAME", "Fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().into()
}

struct Checkout {
    directory: tempfile::TempDir,
    root: PathBuf,
    stamp: PathBuf,
    binary: PathBuf,
    hook: PathBuf,
    head: String,
    /// The configured push-worker PATH: the directory holding the stamped `plangraph`.
    worker_path: String,
}

const CLI: &str = "#!/bin/sh\n# fixture train CLI\nexit 0\n";

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

impl Checkout {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("main checkout");
        let source_hooks = root.join("tools/hooks");
        fs::create_dir_all(&source_hooks).unwrap();
        git(&root, &["init", "-q", "-b", "main"]);
        fs::write(source_hooks.join("pre-push"), "merged hook\n").unwrap();
        git(&root, &["add", "tools/hooks/pre-push"]);
        git(&root, &["commit", "-qm", "fixture"]);
        let head = git(&root, &["rev-parse", "HEAD"]);
        let hook = root.join(".git/hooks/pre-push");
        fs::create_dir_all(hook.parent().unwrap()).unwrap();
        fs::copy(source_hooks.join("pre-push"), &hook).unwrap();
        let bin = directory.path().join("worker bin");
        fs::create_dir(&bin).unwrap();
        let binary = bin.join("plangraph");
        pg_worker_core::executable_test_support::write_private_executable(&binary, CLI);
        let stamp = directory.path().join("build.json");
        fs::write(
            &stamp,
            json!({"head":head, "binaries":[{"path":binary, "sha256": digest(CLI.as_bytes())}]})
                .to_string(),
        )
        .unwrap();
        Self {
            directory,
            root,
            stamp,
            binary,
            hook,
            head,
            worker_path: bin.display().to_string(),
        }
    }

    fn host_agent(&self, head: &str, sync: Option<&Path>) -> Value {
        let request = json!({"root": self.root, "stamp":self.stamp, "head":head, "sync":sync,
                             "push_worker_path": self.worker_path});
        self.agent_request(request, None)
    }

    /// Run the real agent; `ambient` prepends a directory to the agent's own PATH.
    fn agent_request(&self, request: Value, ambient: Option<&Path>) -> Value {
        let mut command = Command::new(env!("CARGO_BIN_EXE_plangraph"));
        if let Some(dir) = ambient {
            let inherited = std::env::var_os("PATH").unwrap_or_default();
            let mut dirs = vec![dir.to_path_buf()];
            dirs.extend(std::env::split_paths(&inherited));
            command.env("PATH", std::env::join_paths(dirs).unwrap());
        }
        let mut child = command
            .args(["landing", "host-agent"])
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(request.to_string().as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }
}

#[test]
fn agent_checks_the_real_checkout_hook_stamp_and_binary_digest() {
    let checkout = Checkout::new();
    let clean = checkout.host_agent(&checkout.head, None);
    for field in ["head", "checkout", "hooks", "build"] {
        assert_eq!(clean[field], checkout.head);
    }
    assert_eq!(clean["verified"], true);
    assert_eq!(
        checkout.host_agent(&"f".repeat(40), None),
        json!({"verified":false, "reason":"main checkout differs from the merged head"}),
    );
    fs::write(&checkout.hook, "stale hook\n").unwrap();
    assert_eq!(
        checkout.host_agent(&checkout.head, None),
        json!({"verified":false, "reason":"hook pre-push differs from the merged tree"}),
    );
    fs::copy(checkout.root.join("tools/hooks/pre-push"), &checkout.hook).unwrap();
    let stamp = fs::read(&checkout.stamp).unwrap();
    let mut wrong_head: Value = serde_json::from_slice(&stamp).unwrap();
    wrong_head["head"] = json!("e".repeat(40));
    fs::write(&checkout.stamp, wrong_head.to_string()).unwrap();
    assert_eq!(
        checkout.host_agent(&checkout.head, None),
        json!({"verified":false, "reason":"build stamp differs from the merged head or lists no binaries"}),
    );
    fs::write(&checkout.stamp, stamp).unwrap();
    fs::write(&checkout.binary, "changed installed binary").unwrap();
    assert_eq!(
        checkout.host_agent(&checkout.head, None),
        json!({"verified":false, "reason":"a stamped installed binary differs"}),
    );
}

#[test]
fn agent_runs_sync_with_the_checkout_and_head_then_rechecks_the_hook() {
    let checkout = Checkout::new();
    fs::write(&checkout.hook, "stale hook\n").unwrap();
    let sync = checkout.directory.path().join("sync");
    pg_worker_core::executable_test_support::write_private_executable(
        &sync,
        "#!/bin/sh\nset -eu\nprintf '%s\\n' \"$1\" \"$2\" > \"$1/sync-receipt\"\ncp \"$1/tools/hooks/pre-push\" \"$1/.git/hooks/pre-push\"\n",
    );
    assert_eq!(
        checkout.host_agent(&checkout.head, Some(&sync))["verified"],
        true
    );
    let receipt = fs::read_to_string(checkout.root.join("sync-receipt")).unwrap();
    assert_eq!(
        receipt,
        format!("{}\n{}\n", checkout.root.display(), checkout.head)
    );
    assert_eq!(fs::read_to_string(&checkout.hook).unwrap(), "merged hook\n");
}

#[test]
fn host_agent_refuses_stamp_without_the_train_cli_and_wrong_path_digest() {
    let checkout = Checkout::new();
    let base = json!({"root": checkout.root, "stamp": checkout.stamp, "head": checkout.head});
    let with_path = |path: Value| {
        let mut request = base.clone();
        request["push_worker_path"] = path;
        request
    };
    let refused = |receipt: Value, reason: &str| {
        assert_eq!(receipt["verified"], false, "{receipt}");
        let text = receipt["reason"].as_str().unwrap();
        assert!(!text.is_empty() && text.contains(reason), "{receipt}");
    };
    let bin = PathBuf::from(&checkout.worker_path);

    // A missing, empty or relative worker PATH refuses, even with the CLI on the ambient PATH.
    for path in [
        Value::Null,
        json!(""),
        json!("worker bin"),
        json!(format!("{}:bin", bin.display())),
    ] {
        refused(
            checkout.agent_request(with_path(path), Some(&bin)),
            "push worker PATH is missing or not a list of absolute directories",
        );
    }

    // A worker PATH without plangraph refuses although the ambient PATH holds the stamped CLI.
    let empty = checkout.directory.path().join("empty bin");
    fs::create_dir(&empty).unwrap();
    refused(
        checkout.agent_request(with_path(json!(empty.display().to_string())), Some(&bin)),
        "plangraph is not on the push worker PATH",
    );

    // A shadow plangraph earlier on the worker PATH refuses and is named.
    let shadow = checkout.directory.path().join("shadow bin");
    fs::create_dir(&shadow).unwrap();
    let shadow_cli = shadow.join("plangraph");
    pg_worker_core::executable_test_support::write_private_executable(
        &shadow_cli,
        "#!/bin/sh\nexit 1\n",
    );
    let shadowed = std::env::join_paths([&shadow, &bin])
        .unwrap()
        .into_string()
        .unwrap();
    let receipt = checkout.agent_request(with_path(json!(shadowed)), Some(&bin));
    refused(receipt.clone(), "whose bytes the build stamp does not list");
    assert!(receipt["reason"]
        .as_str()
        .unwrap()
        .contains(&shadow_cli.display().to_string()));

    // The matching worker bytes pass while the ambient PATH resolves the shadow copy first.
    let passed = checkout.agent_request(with_path(json!(checkout.worker_path)), Some(&shadow));
    assert_eq!(passed["verified"], true, "{passed}");
    for field in ["head", "checkout", "hooks", "build"] {
        assert_eq!(passed[field], checkout.head);
    }

    // A stamp that lists no train CLI refuses, whatever the PATH resolves.
    let other = checkout.directory.path().join("installed");
    fs::write(&other, b"fixture executable bytes").unwrap();
    fs::write(
        &checkout.stamp,
        json!({"head": checkout.head, "binaries": [{"path": other,
               "sha256": digest(b"fixture executable bytes")}]})
        .to_string(),
    )
    .unwrap();
    refused(
        checkout.agent_request(with_path(json!(checkout.worker_path)), None),
        "build stamp lists no plangraph train CLI",
    );
}

#[test]
fn verify_hosts_uses_default_site_config_when_pg_landing_hosts_is_unset() {
    let checkout = Checkout::new();
    let home = checkout.directory.path().join("home");
    let config_dir = home.join(".config/plangraph");
    fs::create_dir_all(&config_dir).unwrap();
    let env_file = config_dir.join("plangraph.env");
    fs::write(&env_file, "").unwrap();

    // Parse the example registry so every required HostRegistry field is valid, then populate
    // three hosts pointing at our local fixture checkout and stamp.
    let mut registry: Value = serde_json::from_str(include_str!(
        "../../../docs/schemas/examples/hosts.example.json"
    ))
    .unwrap();
    let base_repo = registry["hosts"][0]["repos"]["plangraph"].clone();
    let template = registry["hosts"][0].clone();
    registry["self"] = json!("code");
    registry["hosts"] = Value::Array(
        ["code", "workstation", "compact"]
            .iter()
            .map(|id| {
                let mut host = template.clone();
                host["id"] = json!(id);
                host["aliases"] = json!([]);
                host["transport"] = json!("ssh");
                host["ssh_target"] = json!(format!("{id}.example.invalid"));
                host["wsl_distro"] = Value::Null;
                host["env"] = json!({
                    "PATH": checkout.worker_path,
                    "PG_LANDING_BUILD_STAMP": checkout.stamp,
                });
                let mut repos = serde_json::Map::new();
                let mut entry = base_repo.clone();
                entry["root"] = json!(checkout.root);
                entry["remote"] = json!("git@placeholder.invalid:fleet/plangraph.git");
                repos.insert("plangraph".into(), entry);
                host["repos"] = Value::Object(repos);
                host
            })
            .collect(),
    );
    fs::write(config_dir.join("hosts.json"), registry.to_string()).unwrap();

    let fake_bin = checkout.directory.path().join("ssh-bin");
    fs::create_dir_all(&fake_bin).unwrap();
    pg_worker_core::executable_test_support::write_private_executable(
        &fake_bin.join("ssh"),
        &format!(
            "#!/bin/sh\nexec {:?} landing host-agent\n",
            env!("CARGO_BIN_EXE_plangraph")
        ),
    );
    let path_env = format!("{}:/usr/bin:/bin", fake_bin.display());

    // Without PG_LANDING_HOSTS, verify-hosts reads ~/.config/plangraph/hosts.json via site config.
    let output = Command::new(env!("CARGO_BIN_EXE_plangraph"))
        .args(["landing", "verify-hosts", "fleet/plangraph", &checkout.head])
        .env_clear()
        .env("HOME", &home)
        .env("PATH", &path_env)
        .env("PLANGRAPH_ENV_FILE", &env_file)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.contains("PG_LANDING_HOSTS required"),
        "verify-hosts refused default site config path: {stderr}"
    );
    assert!(
        output.status.success(),
        "verify-hosts failed with default hosts.json: {stderr}"
    );

    // PLANGRAPH_SITE_CONFIG can override paths.hosts to another file.
    let custom_hosts = checkout.directory.path().join("custom-hosts.json");
    fs::write(&custom_hosts, registry.to_string()).unwrap();
    fs::remove_file(config_dir.join("hosts.json")).unwrap();
    let site_toml = checkout.directory.path().join("site.toml");
    fs::write(
        &site_toml,
        format!(
            "[paths]\nhosts = {:?}\n",
            custom_hosts.display().to_string()
        ),
    )
    .unwrap();
    let custom = Command::new(env!("CARGO_BIN_EXE_plangraph"))
        .args(["landing", "verify-hosts", "fleet/plangraph", &checkout.head])
        .env_clear()
        .env("HOME", &home)
        .env("PATH", &path_env)
        .env("PLANGRAPH_ENV_FILE", &env_file)
        .env("PLANGRAPH_SITE_CONFIG", &site_toml)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .unwrap();
    assert!(
        custom.status.success(),
        "verify-hosts failed with PLANGRAPH_SITE_CONFIG: {}",
        String::from_utf8_lossy(&custom.stderr)
    );
    let telemetry =
        fs::read_to_string(home.join(".local/state/plangraph/site-commands.jsonl")).unwrap();
    assert!(telemetry.contains("\"command\":\"landing-verify-hosts\""));
    assert!(telemetry.contains("\"outcome\":\"ok\""));

    // A verify-hosts failure records an error telemetry line and enqueues a train-deploy-failed alert.
    let failed = Command::new(env!("CARGO_BIN_EXE_plangraph"))
        .args(["landing", "verify-hosts", "fleet/plangraph", &checkout.head])
        .env_clear()
        .env("HOME", &home)
        .env("PATH", &path_env)
        .env("PLANGRAPH_ENV_FILE", &env_file)
        .env(
            "PG_LANDING_HOSTS",
            checkout.directory.path().join("absent-hosts.json"),
        )
        .output()
        .unwrap();
    assert!(!failed.status.success());
    let telemetry_after =
        fs::read_to_string(home.join(".local/state/plangraph/site-commands.jsonl")).unwrap();
    assert!(telemetry_after.contains("\"outcome\":\"error\""));
    let outbox: Vec<_> = fs::read_dir(home.join(".local/state/plangraph/watchdog/outbox"))
        .unwrap()
        .filter_map(Result::ok)
        .collect();
    assert_eq!(outbox.len(), 1);
    let alert: Value = serde_json::from_slice(&fs::read(outbox[0].path()).unwrap()).unwrap();
    assert_eq!(alert["rule"], "train-deploy-failed");
    assert_eq!(alert["step"], "verify-hosts");
}
