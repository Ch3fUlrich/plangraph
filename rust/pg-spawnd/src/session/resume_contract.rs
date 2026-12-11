use serde_json::Value;

pub(super) const PERMISSION_MODE: &str = "bypassPermissions";

/// Check the command that will actually resume the session against the saved launch settings.
pub(super) fn check(argv: &[&str], saved: &Value, caps: &Value) -> Result<(), String> {
    for (flag, key) in [
        ("--permission-mode", "permission_mode"),
        ("--model", "model"),
        ("--effort", "effort"),
        ("--mcp-config", "mcp"),
        ("--settings", "settings_path"),
    ] {
        let sent = argv
            .windows(2)
            .find_map(|pair| (pair[0] == flag).then_some(pair[1]))
            .filter(|value| !value.is_empty() && !value.starts_with("--"))
            .ok_or_else(|| format!("resume command missing {flag}"))?;
        // Old records omitted fields that the Rust launcher still supplied.
        let expected = match saved.get(key) {
            Some(value) => value
                .as_str()
                .ok_or_else(|| format!("launch record has invalid {key}"))?,
            None if key == "permission_mode" => PERMISSION_MODE,
            None => continue,
        };
        if sent != expected {
            return Err(format!("resume {flag} differs from the launch record"));
        }
    }
    if saved
        .get("launched_caps")
        .is_some_and(|previous| previous != caps)
    {
        return Err("resume context caps differ from the launch record".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::check;
    use serde_json::json;

    #[test]
    fn resume_without_saved_permission_mode_is_refused_by_flag_name() {
        let saved = json!({"permission_mode": "bypassPermissions", "model": "fixture"});
        let caps = json!({"hard": 5000});
        let argv = [
            "claude",
            "--resume",
            "fixture",
            "--model",
            "fixture",
            "--effort",
            "high",
            "--mcp-config",
            "mcp.json",
            "--settings",
            "settings.json",
        ];
        assert_eq!(
            check(&argv, &saved, &caps).unwrap_err(),
            "resume command missing --permission-mode"
        );
        let mut argv = argv.to_vec();
        argv.extend(["--permission-mode", "different"]);
        assert_eq!(
            check(&argv, &saved, &caps).unwrap_err(),
            "resume --permission-mode differs from the launch record"
        );
        *argv.last_mut().unwrap() = "bypassPermissions";
        assert!(check(&argv, &saved, &caps).is_ok());
    }
}
