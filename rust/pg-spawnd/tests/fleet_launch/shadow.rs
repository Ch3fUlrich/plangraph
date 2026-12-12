//! A state-shadow role keeps its measure hook and its ROLE.json across launches.
use super::sandbox::{Launcher, Sandbox, SID};
use serde_json::{json, Value};
use std::fs;

const EVENTS: [&str; 5] = [
    "UserPromptSubmit",
    "Notification",
    "PreToolUse",
    "PostToolUse",
    "Stop",
];

fn launch(s: &Sandbox, role: &str) -> Value {
    let out = s
        .launch(role)
        .args(["--ctx-guard", "110000,170000"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", s.normalize(&out.stderr));
    s.json("child.json")
}

fn settings_path(child: &Value) -> String {
    let argv = child["argv"].as_array().unwrap();
    let at = argv.iter().position(|arg| arg == "--settings").unwrap();
    argv[at + 1].as_str().unwrap().to_owned()
}

fn hooked(path: &str) -> bool {
    let settings: Value = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
    EVENTS.iter().all(|event| {
        settings["hooks"][event].as_array().is_some_and(|groups| {
            groups
                .iter()
                .any(|g| g.to_string().contains("--measure-only"))
        })
    })
}

const NEXT_SID: &str = "87654321-4321-4321-4321-cba987654321";

fn project_dir(s: &Sandbox, cwd: &str) -> String {
    let path = s.path(cwd);
    let name: String = path
        .to_string_lossy()
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' })
        .collect();
    s.path(&format!("home/.claude/projects/{name}"))
        .display()
        .to_string()
}

/// Require the operator seed before starting a configured collector role.
pub fn check_missing_seed(launcher: &Launcher) {
    let s = Sandbox::new(launcher);
    let dir = s.path("home/.config/plangraph/state-shadow");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("writer.env"), "").unwrap();
    let out = s.launch("writer").output().unwrap();
    assert_eq!(out.status.code(), Some(2), "{}", s.normalize(&out.stderr));
    assert!(s.normalize(&out.stderr).contains("missing shadow seed"));
    assert!(s.normalize(&out.stderr).contains("writer.seed.json"));
    assert!(!s.path("child.json").exists());
    assert!(!dir.join("writer.json").exists());
}

pub fn check(launcher: &Launcher) {
    let s = Sandbox::new(launcher);
    let shared = s.path("router/ops/fleet-settings.json");
    let mut profile: Value = serde_json::from_slice(&fs::read(&shared).unwrap()).unwrap();
    pg_worker_core::shadow_follow::register_measure_hook(&mut profile).unwrap();
    fs::write(&shared, serde_json::to_vec(&profile).unwrap()).unwrap();
    let dir = s.path("home/.config/plangraph/state-shadow");
    fs::create_dir_all(&dir).unwrap();
    // The service reads each form as the configured path: routing escapes a space inside and at
    // the end of the path, after a comment that ends in a backslash; plan-order continues the line;
    // writer quotes a path that ends in a space.
    let custom = s.path("custom dir/routing collector.json ");
    let continued = s.path("po-cfg/plan-order-collector.json");
    let quoted = s.path("quoted cfg/writer collector.json ");
    let location = |role: &str| match role {
        "routing" => custom.clone(),
        "plan-order" => continued.clone(),
        _ => quoted.clone(),
    };
    let stale = || {
        for role in ["routing", "plan-order", "writer"] {
            // Each collector's env file moves its configuration away from the default.
            let env = match role {
                "routing" => format!(
                    "# a note that ends in a backslash \\\nPLANGRAPH_STATE_CONFIG = {}\n",
                    custom.display().to_string().replace(' ', "\\ ")
                ),
                "plan-order" => {
                    let path = continued.display().to_string();
                    let (head, tail) = path.split_at(path.len() - "collector.json".len());
                    format!("PLANGRAPH_STATE_CONFIG={head}\\\n{tail}\n")
                }
                _ => format!("PLANGRAPH_STATE_CONFIG=\"{}\"\n", quoted.display()),
            };
            fs::write(dir.join(format!("{role}.env")), env).unwrap();
            fs::write(
                dir.join(format!("{role}.seed.json")),
                json!({"principal": "p"}).to_string(),
            )
            .unwrap();
            fs::create_dir_all(location(role).parent().unwrap()).unwrap();
            fs::write(
                location(role),
                json!({"role": role, "session_id": "stale-9", "transcript": "/gone/stale-9.jsonl", "principal": "stale"})
                    .to_string(),
            )
            .unwrap();
        }
    };
    stale();
    let dry = s
        .launch("writer")
        .args(["--ctx-guard", "110000,170000", "--dry-run"])
        .output()
        .unwrap();
    assert_eq!(dry.status.code(), Some(0), "{}", s.normalize(&dry.stderr));
    assert!(s
        .normalize(&dry.stdout)
        .contains("launch-settings/role-writer.json"));
    assert!(!s.path("state/launch-settings/role-writer.json").exists());
    fs::remove_file(&quoted).unwrap();
    let routing = settings_path(&launch(&s, "routing"));
    let plan_order = settings_path(&launch(&s, "plan-order"));
    let writer = settings_path(&launch(&s, "writer"));
    let review = settings_path(&launch(&s, "review"));
    assert_ne!(routing, plan_order, "equal caps must not share a file");
    assert!(hooked(&routing) && hooked(&plan_order) && hooked(&writer));
    assert!(
        !fs::read_to_string(review)
            .unwrap()
            .contains("--measure-only"),
        "the hook leaked to a role without a collector"
    );
    for role in ["routing", "plan-order", "writer"] {
        let config: Value =
            serde_json::from_str(&fs::read_to_string(location(role)).unwrap()).unwrap();
        assert_eq!(config["session_id"], SID, "{role}");
        assert_eq!(config["principal"], "p");
        assert!(config["transcript"]
            .as_str()
            .unwrap()
            .ends_with(&format!("/{SID}.jsonl")));
    }
    for role in ["routing", "plan-order", "writer"] {
        assert!(
            !dir.join(format!("{role}.json")).exists(),
            "the default file of {role} was written beside the configured one"
        );
    }
    // A recycle in another worktree with another session id regenerates the settings and moves
    // ROLE.json to the new transcript.
    fs::create_dir(s.path("work2")).unwrap();
    fs::write(s.path("child.stdout"), format!("{NEXT_SID}\n")).unwrap();
    fs::remove_file(&routing).unwrap();
    let out = s
        .launch_at("routing", "work2")
        .args(["--ctx-guard", "110000,170000"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", s.normalize(&out.stderr));
    assert_eq!(settings_path(&s.json("child.json")), routing);
    assert!(hooked(&routing), "the hook is regenerated after a relaunch");
    let config: Value = serde_json::from_str(&fs::read_to_string(&custom).unwrap()).unwrap();
    assert_eq!(config["session_id"], NEXT_SID);
    assert_eq!(
        config["transcript"],
        format!("{}/{NEXT_SID}.jsonl", project_dir(&s, "work2"))
    );
}
