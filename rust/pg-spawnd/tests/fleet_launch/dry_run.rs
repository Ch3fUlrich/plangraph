use super::sandbox::{writer_prompt, Launcher, Sandbox, LOCAL, PROMPT};
use serde::Deserialize;
use serde_json::json;
use std::fs;

pub(super) const ROUTER_CORE_APPEND: &str = "\n\nInvoke the skill router-core at startup (skills/router-core/SKILL.md in the plangraph checkout). Follow its Batch mode procedure for multi-item router work.";

#[derive(Deserialize)]
struct Case {
    name: String,
    role: String,
    session_role: String,
    flags: Vec<String>,
    window: u32,
    caps: String,
    deny_question: bool,
}

/// Compare previews, including the destination host label on plain Rust writer briefs.
pub fn check(launcher: &Launcher) {
    let cases: Vec<Case> =
        serde_json::from_str(include_str!("../fixtures/fleet-launch/dry-run.json")).unwrap();
    for case in cases {
        eprintln!("checking {} preview", case.name);
        let s = Sandbox::new(launcher);
        let settings = format!("$ROOT/state/launch-settings/caps-{}.json", case.caps);
        let expected = include_str!("../fixtures/fleet-launch/dry-run.txt")
            .replace("$WINDOW", &case.window.to_string())
            .replace("$SETTINGS", &settings)
            .replace("$ROLE", &case.session_role)
            .replace(
                "$DENY_QUESTION",
                if case.deny_question {
                    ",AskUserQuestion"
                } else {
                    ""
                },
            );
        // Only the Rust launcher appends the router-core startup instruction.
        let expected = if case.role == "routing" && matches!(launcher, Launcher::Rust(_)) {
            let style = fs::read_to_string(s.path("router/ops/terse-style.txt")).unwrap();
            let length =
                style.trim_end_matches('\n').chars().count() + ROUTER_CORE_APPEND.chars().count();
            expected.replace("<881 chars>", &format!("<{length} chars>"))
        } else {
            expected
        };
        let expected = if case.session_role == "writer" && matches!(launcher, Launcher::Rust(_)) {
            let prompt = writer_prompt(PROMPT, LOCAL);
            expected.replace("<14 chars>", &format!("<{} chars>", prompt.chars().count()))
        } else {
            expected
        };
        let stderr = format!(
            "fleet-launch: admission allowed\nfleet-launch: dry run: {settings} is written by the real launch (lean profile + both compact variables = {})\n",
            case.window
        );
        let out = s
            .launch(&case.role)
            .args(case.flags)
            .arg("--dry-run")
            .output()
            .unwrap();
        s.expect(&out, 0, &expected, &stderr);
        s.no_launch();
        let text = String::from_utf8_lossy(&out.stdout);
        assert_fixed_permission_mode(case.name.as_str(), text.split_whitespace());
    }
    if matches!(launcher, Launcher::Pinned(_) | Launcher::Rust(_)) {
        check_pinned_profile(launcher);
    }
}

/// Fleet seats are attended operator sessions launched in `bypassPermissions` by decision; the
/// launcher owns that flag, a card cannot widen it, and no wider flag is ever added.
pub(super) fn assert_fixed_permission_mode<'a>(name: &str, args: impl Iterator<Item = &'a str>) {
    let args: Vec<&str> = args.collect();
    let modes: Vec<&&str> = args
        .iter()
        .enumerate()
        .filter(|(_, arg)| arg.starts_with("--permission-mode"))
        .map(|(at, _)| &args[at + 1])
        .collect();
    assert_eq!(
        modes,
        [&"bypassPermissions"],
        "{name}: one pinned permission mode"
    );
    for wider in ["danger-full-access", "--dangerously-skip-permissions"] {
        assert!(
            !args.iter().any(|arg| arg.contains(wider)),
            "{name} launches with {wider}"
        );
    }
}

fn check_pinned_profile(launcher: &Launcher) {
    let s = Sandbox::new(launcher);
    let profile = "router/ops/fleet-settings.json";
    let mut settings = s.json(profile);
    settings["env"]["AUTOOS_CTX_HANDOFF"] = json!("110000");
    settings["env"]["AUTOOS_CTX_HARD"] = json!("170000");
    for key in [
        "CLAUDE_CODE_AUTO_COMPACT_WINDOW",
        "CLAUDE_CODE_IDLE_COMPACT_MIN_TOKENS",
    ] {
        settings["env"][key] = json!("400000");
    }
    s.write_json(profile, settings);
    let out = s
        .launch("review")
        .args(["--ctx-guard", "110000,170000", "--dry-run"])
        .output()
        .unwrap();
    let expected = include_str!("../fixtures/fleet-launch/dry-run.txt")
        .replace("$WINDOW", "400000")
        .replace("$SETTINGS", "$ROOT/router/ops/fleet-settings.json")
        .replace("$ROLE", "review")
        .replace("$DENY_QUESTION", ",AskUserQuestion");
    s.expect(&out, 0, &expected, "fleet-launch: admission allowed\n");
    s.no_launch();
}
