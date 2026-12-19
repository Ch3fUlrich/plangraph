use serde_json::json;
use std::{
    env, fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::Command,
};

/// Give sequential fixture launches one local writer place on any CI runner.
pub(super) fn write_local_registry(home: &Path, repo: &Path, python: &Path, import_root: &str) {
    let config = home.join(".config/plangraph");
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("hosts.json"),
        json!({
            "version": 1,
            "self": "fixture",
            "public_repos": [],
            "hosts": [{
                "id": "fixture",
                "aliases": [],
                "transport": "local",
                "os": "linux",
                "state_dir": home.join("state"),
                "roles": ["implement", "review"],
                "session_mb": 1000,
                "writer_places": 1,
                "repos": {"plangraph": {
                    "root": repo, "python": python, "import_roots": [import_root],
                    "remote": "origin", "worktrees_root": home.join("trees"), "cache_env": {}
                }},
                "caps": {"max_runs":10, "max_writers":1, "max_seats":2, "max_sessions":1, "mem_floor_mb":3000},
                "warmup": {"warmup_s":1, "ramp_mb": {"implement":2048}}
            }]
        })
        .to_string(),
    )
    .unwrap();
}

/// Configure the legacy fixture to request card data from this test binary.
pub(super) fn command(test: &str) -> String {
    json!([
        env::current_exe().unwrap(),
        "--exact",
        format!("card_fixture::{test}"),
        "--nocapture"
    ])
    .to_string()
}

/// Report completed fixture work and optionally exercise a stale slice footer.
#[test]
fn write_status() {
    if env::var_os("PG_TEST_FIXTURE_WRITE_STATUS").is_none() {
        return;
    }
    let mut mode = String::new();
    std::io::stdin().read_to_string(&mut mode).unwrap();
    let output = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let head = std::str::from_utf8(&output.stdout).unwrap().trim();
    let record: serde_json::Value =
        serde_json::from_slice(&fs::read("../record.json").unwrap()).unwrap();
    let path = PathBuf::from(record["writer_status_path"].as_str().unwrap());
    let footer = if mode == "stale" {
        "0".repeat(40)
    } else {
        head.to_owned()
    };
    let mut status = String::new();
    for key in record["item_keys"].as_array().unwrap() {
        let key = key.as_str().unwrap();
        if key == "demo:SECOND" {
            status.push_str("SKIPPED demo:SECOND Fixture exercises batch admission only\n");
        } else {
            status.push_str(&format!("DONE {key} {head}\n"));
        }
    }
    status.push_str(&format!(
        "batch DONE\nHEAD: {footer}\nREVIEW: none\nVERDICT: REQUEST_CHANGES\n"
    ));
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, status).unwrap();
}

/// Emit one launch card for the requested native writer scenario.
#[test]
fn emit_card() {
    let Some(scenario) = env::var_os("PG_TEST_NATIVE_CARD") else {
        return;
    };
    let dir = PathBuf::from(env::var_os("FIXTURE_DIR").unwrap());
    let mut card = json!({
        "run_kind": "native-codex",
        "repo": dir.join("checkout"),
        "base_ref": "refs/heads/main",
        "base_reason": "Exercise explicitly pinned pushed and host-local fixture refs",
        "item_key": "demo:FIXTURE",
        "review_leg": "claude-sonnet-5-5-high",
        "review_override_reason": "D-6550 fixture credential review"
    });
    match scenario.to_str().unwrap() {
        "stale" | "writer" => {
            let review = dir.join("review");
            card["review_dir"] = json!(review);
            card["writer_status_path"] = json!(review.join(&scenario).with_extension("txt"));
        }
        "lifecycle" => {}
        _ => panic!("unexpected native writer fixture scenario {scenario:?}"),
    }
    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "\n{card}").unwrap();
    stdout.flush().unwrap();
    // Keep the JSON as the last line by exiting before libtest prints its footer.
    std::process::exit(0);
}
