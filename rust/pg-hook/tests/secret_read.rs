#![cfg(unix)]
use serde_json::json;
use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};

#[test]
fn credential_read_guard_refuses_content_and_allows_metadata() {
    let fixture = tempfile::tempdir().unwrap();
    let home = fixture.path();
    let config = home.join(".config/plangraph");
    fs::create_dir_all(&config).unwrap();
    let key = config.join("fixture.key");
    fs::write(&key, "synthetic fixture contents\n").unwrap();

    let cases = [
        ("Bash", json!({"command":"cat ~/.config/plangraph/*"}), true),
        (
            "Bash",
            json!({"command":"cat ~/.config/plangraph/fixture.key"}),
            true,
        ),
        (
            "Bash",
            json!({"command":"head ~/.config/plan*/fixture.*"}),
            true,
        ),
        (
            "Bash",
            json!({"command":"grep sample ~/.config/plangraph/fixture.key"}),
            true,
        ),
        (
            "Bash",
            json!({"command":"grep -l sample ~/.config/plangraph/fixture.key"}),
            false,
        ),
        (
            "Bash",
            json!({"command":"grep -c sample ~/.config/plangraph/fixture.key"}),
            false,
        ),
        ("Read", json!({"file_path":key}), true),
        ("Bash", json!({"command":"ls ~/.config/plangraph"}), false),
        (
            "Bash",
            json!({"command":"stat ~/.config/plangraph/fixture.key"}),
            false,
        ),
        (
            "Bash",
            json!({"command":"wc -c ~/.config/plangraph/fixture.key"}),
            false,
        ),
    ];
    #[cfg(unix)]
    let cases = {
        std::os::unix::fs::symlink(&config, home.join("alias")).unwrap();
        cases
            .into_iter()
            .chain([("Bash", json!({"command":"cat alias/*.key"}), true)])
    };

    for (tool, input, denied) in cases {
        let mut hook = Command::new(env!("CARGO_BIN_EXE_pg-hook"))
            .arg("secret-read")
            .env("HOME", home)
            .env_remove("XDG_CONFIG_HOME")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(
            hook.stdin.take().unwrap(),
            "{}",
            json!({"hook_event_name":"PreToolUse", "cwd":home, "tool_name":tool, "tool_input":input})
        )
        .unwrap();
        let result = hook.wait_with_output().unwrap();
        assert_eq!(
            result.status.code(),
            Some(if denied { 2 } else { 0 }),
            "{input}"
        );
        assert!(result.stdout.is_empty());
        if denied {
            let message = String::from_utf8(result.stderr).unwrap();
            assert!(message.starts_with("secret-read: refused") && message.contains("fixture.key"));
            assert!(message.contains("stat") && !message.contains("synthetic fixture contents"));
        }
    }
}
