//! Local CLI transport doubles for feeder integration tests.

use pg_worker_core::executable_test_support::write_private_executable;
use serde_json::{json, Value};
use std::{fs, path::PathBuf, process::Command};

pub const CONFIG: &str = ".config/plangraph";
pub const MARKER: &str = ".config/plangraph/feeder.off";
pub const STATE: &str = ".local/state/plangraph/feeder";
pub const RECEIPT: &str = ".local/state/plangraph/feeder/launch-old/receipt.json";
pub const JOURNAL: &str = ".local/state/plangraph/feeder/events.jsonl";
pub const FIXED_FACTS: &[&str] = &["--facts", "facts.json"];

pub struct Feeder {
    home: tempfile::TempDir,
    now: i64,
    host: &'static str,
}

impl Feeder {
    pub fn new(host: &'static str) -> Self {
        let f = Self {
            home: tempfile::tempdir().unwrap(),
            now: chrono::Utc::now().timestamp(),
            host,
        };
        for dir in ["bin", "docs/specs", CONFIG, STATE] {
            fs::create_dir_all(f.at(dir)).unwrap();
        }
        f.write("token", "fixture-token");
        f.write("fixture.env", "");
        f.write("rules.md", "fixture rules");
        f.write(
            "policy.toml",
            format!(
                "ram_per_run_bytes = 1\nram_floor_bytes = 0\nwindows_ram_floor_bytes = 0\n\
                 disk_floor_bytes = 1\ncpu_pressure_max_percent = 100\n[max_writers]\n{host} = 1\n",
            ),
        );
        f.write(
            "facts.json",
            json!({"host":host,"observed_at":f.now,"free_ram_bytes":16000000000u64,
                "free_disk_bytes":24000000000u64})
            .to_string(),
        );
        for (number, path) in [(1, "src/one.rs"), (2, "src/two.rs")] {
            let key = format!("AAA-{number}");
            let card = json!({"cards":{&key:{"write_set":[path]}}});
            f.write(&format!("docs/specs/{key}.card.yaml"), card.to_string());
        }
        f.write("runs.json", r#"{"runs":[]}"#);
        f.write(
            "ready.json",
            r#"{"items":[{"key":"plangraph:AAA-1","state":"open","priority":20},{"key":"plangraph:AAA-2","state":"open","priority":10}]}"#,
        );
        f.write("held-other", "99\n");
        f.script(
            "curl",
            r#"
previous= data= verb= write_out=
for arg do
    if [ "$previous" = --data ]; then data=$arg; fi
    if [ "$previous" = --write-out ]; then write_out=$arg; fi
    case "$arg" in http://fixture.invalid/v1/*) verb=${arg##*/} ;; esac
    previous=$arg
done
[ "$write_out" = "$(printf '\n%%{http_code}\n%%{content_type}\n%%{size_download}')" ] || exit 1
status=200 content_type=application/json
case "$verb" in
    ready\?*) if [ -f "$HOME/ready-status" ]; then status=$(/bin/cat "$HOME/ready-status"); fi ;;
esac
if [ "$status" = 204 ]; then
    printf '\n204\n\n0'
    exit 0
fi
body=$(
case "$verb" in
    ready\?*) /bin/cat "$HOME/ready.json" ;;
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
) || exit 1
LC_ALL=C
printf '%s\n%s\n%s\n%s' "$body" "$status" "$content_type" "${#body}"
"#,
        );
        f.script(
            "python3",
            r#"
case "$*" in
    *'cli ps'*)
        if [ -f "$HOME/spawns" ] && [ -f "$HOME/list-after-spawn" ]; then
            [ "$4" = --local ] || exit 1
            set -- "$HOME"/.local/share/plangraph/handoffs/plan-order/reviews/status-*.txt
            printf '{"runs":[{"role":"implement","run_id":"run-recovered","status":"running","writer_status_path":"%s"}]}' "$1"
        else
            /bin/cat "$HOME/runs.json"
        fi ;;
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

    pub fn seed_terminal_no_commit(&self) -> String {
        fs::create_dir_all(self.at(RECEIPT).parent().unwrap()).unwrap();
        let original =
            json!({"run_id":"run-old","claim_epochs":{"plangraph:OLD-1":41}}).to_string();
        self.write(RECEIPT, &original);
        self.write("held-41", "41\n");
        self.write(
            "runs.json",
            r#"{"runs":[{"run_id":"run-old","role":"implement","status":"failed","ended":2.0,"exit_code":7,"reason":"no_commit: fixture"}]}"#,
        );
        original
    }

    pub fn at(&self, name: &str) -> PathBuf {
        self.home.path().join(name)
    }

    pub fn write(&self, name: &str, body: impl AsRef<[u8]>) {
        fs::write(self.at(name), body).unwrap();
    }

    fn script(&self, name: &str, body: &str) {
        write_private_executable(
            self.at(&format!("bin/{name}")),
            format!("#!/bin/sh\n{body}"),
        );
    }

    pub fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_plangraph"));
        command
            .current_dir(self.home.path())
            .env_clear()
            .env("HOME", self.home.path())
            .env("TMPDIR", self.home.path())
            .env("PATH", self.at("bin"))
            .env("PLANGRAPH_HOST_NAME", self.host)
            .env("PLANGRAPH_ENV_FILE", self.at("fixture.env"))
            .env("PG_URL", "http://fixture.invalid")
            .env("PG_TOKEN_FILE", self.at("token"))
            .env("FIXTURE_TIME", self.now.to_string());
        command
    }

    pub fn feed_command(&self) -> Command {
        let mut command = self.command();
        command.args([
            "feed",
            "--once",
            "--policy",
            "policy.toml",
            "--house-rules",
            "rules.md",
        ]);
        command
    }

    pub fn feed(&self, receipt: &str, options: &[&str]) -> (i32, Value) {
        let out = self
            .feed_command()
            .env("FIXTURE_RECEIPT", receipt)
            .args(options)
            .output()
            .unwrap();
        assert!(!self.at("unexpected").exists());
        let row: Value = serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&out.stderr)));
        (out.status.code().unwrap(), row)
    }

    pub fn rows(&self, name: &str) -> Vec<Value> {
        fs::read_to_string(self.at(name))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}
