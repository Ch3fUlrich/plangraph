#![cfg(target_os = "linux")]

use pg_worker_core::executable_test_support::write_private_executable;
use serde_json::{json, Value};
use std::io::ErrorKind;
use std::os::unix::fs::symlink;
use std::{fs, path::PathBuf, process::Command};

const CONFIG: &str = ".config/plangraph";
const MARKER: &str = ".config/plangraph/feeder.off";
const STATE: &str = ".local/state/plangraph/feeder";
const RECEIPT: &str = ".local/state/plangraph/feeder/launch-old/receipt.json";
const JOURNAL: &str = ".local/state/plangraph/feeder/events.jsonl";
const REVIEWS: &str = ".local/share/plangraph/handoffs/plan-order/reviews";
const FIXED_FACTS: &[&str] = &["--facts", "facts.json"];

struct Feeder {
    home: tempfile::TempDir,
    now: i64,
}

impl Feeder {
    fn new() -> Self {
        let f = Self {
            home: tempfile::tempdir().unwrap(),
            now: chrono::Utc::now().timestamp(),
        };
        for dir in ["bin", "docs/specs", CONFIG, STATE] {
            fs::create_dir_all(f.at(dir)).unwrap();
        }
        f.write("token", "fixture-token");
        f.write("fixture.env", "");
        f.write("rules.md", "fixture rules");
        f.write(
            "policy.toml",
            "ram_per_run_bytes = 1\nram_floor_bytes = 0\nwindows_ram_floor_bytes = 0\n\
             disk_floor_bytes = 1\ncpu_pressure_max_percent = 100\n[max_writers]\natlas = 1\n",
        );
        f.write(
            "facts.json",
            json!({"host":"atlas","observed_at":f.now,"free_ram_bytes":16000000000u64,
                "free_disk_bytes":24000000000u64})
            .to_string(),
        );
        for (number, path) in [(1, "src/one.rs"), (2, "src/two.rs")] {
            let key = format!("AAA-{number}");
            let card = json!({"cards":{&key:{"write_set":[path]}}});
            f.write(&format!("docs/specs/{key}.card.yaml"), card.to_string());
        }
        f.write("runs.json", r#"{"runs":[]}"#);
        f.write("held-other", "99\n");
        f.script(
            "curl",
            r#"
previous= data= verb=
for arg do
    if [ "$previous" = --data ]; then data=$arg; fi
    case "$arg" in http://fixture.invalid/v1/*) verb=${arg##*/} ;; esac
    previous=$arg
done
case "$verb" in
    ready\?*)
        printf '{"items":[{"key":"plangraph:AAA-1","state":"open","priority":20},{"key":"plangraph:AAA-2","state":"open","priority":10}]}' ;;
    attempts\?*) printf '[]' ;;
    snapshot\?*) printf '{"items":[]}' ;;
    whoami\?*) printf '{"name":"fixture","role":"worker"}' ;;
    claim\?*)
        printf '%s\n' "$data" >> "$HOME/claims"
        case "$data" in
            '{"key":"plangraph:AAA-1"}') epoch=11 ;;
            '{"key":"plangraph:AAA-2"}') epoch=22 ;;
            *) exit 1 ;;
        esac
        printf '%s\n' "$epoch" > "$HOME/held-$epoch"
        printf '{"epoch":%s}' "$epoch" ;;
    release\?*)
        printf '%s\n' "$data" >> "$HOME/releases"
        case "$data" in
            '{"epoch":11,"key":"plangraph:AAA-1"}'|'{"key":"plangraph:AAA-1","epoch":11}') epoch=11 ;;
            '{"epoch":22,"key":"plangraph:AAA-2"}'|'{"key":"plangraph:AAA-2","epoch":22}') epoch=22 ;;
            '{"epoch":41,"key":"plangraph:OLD-1"}'|'{"key":"plangraph:OLD-1","epoch":41}') epoch=41 ;;
            *) exit 1 ;;
        esac
        IFS= read -r current < "$HOME/held-$epoch" || exit 1
        [ "$current" = "$epoch" ] || exit 1
        /bin/rm "$HOME/held-$epoch" || exit 1
        printf '{}' ;;
    *) printf '%s\n' "$verb" >> "$HOME/unexpected"; exit 1 ;;
esac
printf '\n200'
"#,
        );
        f.script(
            "python3",
            r#"
case "$*" in
    *'cli ps'*) /bin/cat "$HOME/runs.json" ;;
    *'cli spawn'*)
        printf 'spawn\n' >> "$HOME/spawns"
        printf '%s\n' "$FIXTURE_RECEIPT"
        exit 2 ;;
    *fetch_snapshot_rows*)
        printf '[{"provider":"codex","window_key":"w","remaining_percentage":80,"created_at":%s}]' "$FIXTURE_TIME" ;;
    *) printf '%s\n' "$*" >> "$HOME/unexpected"; exit 1 ;;
esac
"#,
        );
        f.script("powershell.exe", "printf '1048576\\n'");
        f
    }

    fn at(&self, name: &str) -> PathBuf {
        self.home.path().join(name)
    }

    fn write(&self, name: &str, body: impl AsRef<[u8]>) {
        fs::write(self.at(name), body).unwrap();
    }

    fn script(&self, name: &str, body: &str) {
        write_private_executable(
            self.at(&format!("bin/{name}")),
            format!("#!/bin/sh\n{body}"),
        );
    }

    fn feed(&self, receipt: &str, options: &[&str]) -> (i32, Value) {
        let out = Command::new(env!("CARGO_BIN_EXE_plangraph"))
            .current_dir(self.home.path())
            .env_clear()
            .env("HOME", self.home.path())
            .env("TMPDIR", self.home.path())
            .env("PATH", self.at("bin"))
            .env("PLANGRAPH_HOST_NAME", "atlas")
            .env("PLANGRAPH_ENV_FILE", self.at("fixture.env"))
            .env("PG_URL", "http://fixture.invalid")
            .env("PG_TOKEN_FILE", self.at("token"))
            .env("FIXTURE_TIME", self.now.to_string())
            .env("FIXTURE_RECEIPT", receipt)
            .args([
                "feed",
                "--once",
                "--policy",
                "policy.toml",
                "--house-rules",
                "rules.md",
            ])
            .args(options)
            .output()
            .unwrap();
        assert!(!self.at("unexpected").exists());
        let row: Value = serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&out.stderr)));
        (out.status.code().unwrap(), row)
    }

    fn rows(&self, name: &str) -> Vec<Value> {
        fs::read_to_string(self.at(name))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

#[test]
fn pending_receipt_is_unchanged_while_marker_is_present_or_unreadable() {
    for marker in ["file", "dangling link", "stat error"] {
        let f = Feeder::new();
        match marker {
            "file" => f.write(MARKER, ""),
            "dangling link" => symlink("fixture-target", f.at(MARKER)).unwrap(),
            "stat error" => {
                fs::remove_dir(f.at(CONFIG)).unwrap();
                symlink("plangraph", f.at(CONFIG)).unwrap();
                assert_ne!(
                    fs::symlink_metadata(f.at(MARKER)).unwrap_err().kind(),
                    ErrorKind::NotFound
                );
            }
            _ => unreachable!(),
        }
        fs::create_dir_all(f.at(RECEIPT).parent().unwrap()).unwrap();
        let original =
            json!({"run_id":"run-old","claim_epochs":{"plangraph:OLD-1":41}}).to_string();
        f.write(RECEIPT, &original);
        f.write("held-41", "41\n");
        f.write(
            "runs.json",
            r#"{"runs":[{"run_id":"run-old","role":"implement","status":"failed","ended":2.0,"exit_code":7,"reason":"no_commit: fixture"}]}"#,
        );

        let (exit, held) = f.feed("", &["--live-facts"]);
        assert!(
            f.at(RECEIPT).is_file(),
            "{marker}: terminal receipt was pruned; event={held}"
        );
        assert_eq!(exit, 0, "{held}");
        assert_eq!(held["decision"], "refused");
        assert_eq!(held["reason"], "kill_switch");
        assert_eq!(held["refusals"], json!(["kill_switch"]));
        assert_eq!(held["dry_run"], false);
        assert_eq!(f.rows(JOURNAL), [held.clone()]);

        let (exit, preview) = f.feed("", &["--live-facts", "--readback"]);
        assert_eq!(exit, 0, "{preview}");
        assert_eq!(preview["decision"], "would_spawn");
        assert_eq!(preview["kill_switch_ignored"], true);
        assert_eq!(preview["dry_run"], true);
        assert_eq!(f.rows(JOURNAL), [held]);
        assert_eq!(fs::read_to_string(f.at(RECEIPT)).unwrap(), original);
        assert_eq!(fs::read_to_string(f.at("held-41")).unwrap(), "41\n");
        for file in ["claims", "releases", "spawns", REVIEWS] {
            assert!(!f.at(file).exists(), "unexpected held tick effect: {file}");
        }

        if marker == "stat error" {
            fs::remove_file(f.at(CONFIG)).unwrap();
            fs::create_dir(f.at(CONFIG)).unwrap();
        } else {
            fs::remove_file(f.at(MARKER)).unwrap();
        }
        let (_, open) = f.feed(r#"{"status":"queued","run_id":"run-next"}"#, FIXED_FACTS);
        assert_eq!(open["decision"], "pending");
        assert!(!f.at(RECEIPT).exists());
        assert!(!f.at("held-41").exists());
        assert_eq!(
            f.rows("releases"),
            [json!({"key":"plangraph:OLD-1","epoch":41})]
        );
    }
}

#[test]
fn spawn_release_requires_definitive_outcome_and_uses_owned_batch_epochs() {
    for (receipt, definitive) in [
        (
            r#"{"status":"refused","run_id":"run-refused","exit_code":2}"#,
            true,
        ),
        (
            r#"{"status":"failed","run_id":"run-failed","ended":2.0,"exit_code":2}"#,
            true,
        ),
        (
            r#"{"status":"cancelled","run_id":"run-cancelled","ended":2.0,"exit_code":2}"#,
            true,
        ),
        (
            r#"{"status":"failed","run_id":"run-survivors","reason":"kill_incomplete","survivors":[42]}"#,
            false,
        ),
        (
            r#"{"status":"failed","run_id":"run-unsettled","exit_code":2}"#,
            false,
        ),
        (r#"{"status":"unknown"}"#, false),
        ("truncated receipt", false),
    ] {
        let f = Feeder::new();
        let (exit, row) = f.feed(receipt, FIXED_FACTS);
        assert_eq!(exit, 2, "{row}");
        assert_eq!(row["decision"], "refused");
        assert_eq!(row["error"], true);
        assert_eq!(f.rows(JOURNAL), [row.clone()]);
        assert_eq!(fs::read_to_string(f.at("spawns")).unwrap(), "spawn\n");
        assert_eq!(
            f.rows("claims"),
            [
                json!({"key":"plangraph:AAA-1"}),
                json!({"key":"plangraph:AAA-2"})
            ]
        );
        let reason = row["reason"].as_str().unwrap();
        if definitive {
            assert!(reason.starts_with("spawn failed; claim released:"), "{row}");
            assert_eq!(
                f.rows("releases"),
                [
                    json!({"key":"plangraph:AAA-1","epoch":11}),
                    json!({"key":"plangraph:AAA-2","epoch":22})
                ],
            );
        } else {
            assert!(
                reason.starts_with("spawn outcome uncertain; claims retained:"),
                "{row}"
            );
            assert!(!f.at("releases").exists());
        }
        for epoch in [11, 22] {
            assert_eq!(f.at(&format!("held-{epoch}")).exists(), !definitive);
        }
        assert_eq!(fs::read_to_string(f.at("held-other")).unwrap(), "99\n");
        assert_eq!(fs::read_dir(f.at(REVIEWS)).unwrap().count(), 1);
        assert!(fs::read_dir(f.at(STATE)).unwrap().all(|e| !e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("launch-")));
    }
}
