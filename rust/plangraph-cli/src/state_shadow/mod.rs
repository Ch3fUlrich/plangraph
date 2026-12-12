//! Collect role-scoped observations for shadow digests.
mod github;
mod journal;
mod local;
mod quota_file;
mod sources;
mod wake;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

const SOURCES: &[&str] = &[
    "keeper",
    "messages",
    "items",
    "ready",
    "hosts",
    "runs",
    "inbox",
    "transcript",
    "decisions",
    "github",
    "main",
    "quota",
];

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    role: String,
    principal: String,
    directory: PathBuf,
    inbox: PathBuf,
    transcript: PathBuf,
    session_id: String,
    data_repo: PathBuf,
    decision_base: String,
    github_repo: String,
    github_since: String,
    #[serde(default)]
    pull_requests: Vec<u64>,
    #[serde(default)]
    item_keys: Vec<String>,
    quota: PathBuf,
    #[serde(default = "lease_margin")]
    lease_margin_seconds: i64,
    /// The timer interval of `state wake`: one digest wake per interval.
    #[serde(default = "wake_interval")]
    wake_interval_seconds: i64,
}

fn lease_margin() -> i64 {
    600
}

fn wake_interval() -> i64 {
    600
}

#[derive(Clone, Default, Deserialize, Serialize)]
struct Bookmark {
    cursor: Value,
    failures: u32,
}

#[derive(Serialize, Deserialize, Default)]
struct Checkpoint {
    scan: u64,
    bytes: u64,
    bookmarks: BTreeMap<String, Bookmark>,
}

#[derive(Deserialize, Serialize)]
struct Event {
    source: String,
    kind: String,
    urgent: bool,
    untrusted: bool,
    data: Value,
}

impl Event {
    fn new(source: &str, kind: &str, data: Value) -> Self {
        Self {
            source: source.into(),
            kind: kind.into(),
            urgent: false,
            untrusted: false,
            data,
        }
    }
}

type Env = BTreeMap<String, String>;
type Observation = (Value, Vec<Event>, bool);
type Result<T> = std::result::Result<T, String>;

type SourceReads = BTreeMap<&'static str, mpsc::Receiver<Result<Observation>>>;

fn scan(
    config: &Arc<Config>,
    keeper: &Arc<crate::keeper_events::Client>,
    state: &mut Checkpoint,
    directory: &std::path::Path,
    pending: &mut SourceReads,
) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(20);
    for &source in SOURCES {
        if let std::collections::btree_map::Entry::Vacant(entry) = pending.entry(source) {
            let cursor = state
                .bookmarks
                .get(source)
                .cloned()
                .unwrap_or_default()
                .cursor;
            let (sender, receiver) = mpsc::channel();
            let config = Arc::clone(config);
            let keeper = Arc::clone(keeper);
            entry.insert(receiver);
            std::thread::spawn(move || {
                let _ = sender.send(sources::read(source, &config, &keeper, cursor));
            });
        }
    }
    let mut next = Checkpoint {
        scan: state.scan.checked_add(1).ok_or("scan number exhausted")?,
        bytes: state.bytes,
        bookmarks: state.bookmarks.clone(),
    };
    let mut events = Vec::new();
    for &source in SOURCES {
        let reading =
            pending[source].recv_timeout(deadline.saturating_duration_since(Instant::now()));
        let reading = match reading {
            Ok(result) => {
                pending.remove(source);
                result
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                pending.remove(source);
                Err("source stopped".into())
            }
            // Keep at most one outstanding read per source. A late result
            // still belongs to the same bookmark, which has not advanced.
            Err(mpsc::RecvTimeoutError::Timeout) => Err("source timeout".into()),
        };
        let bookmark = next.bookmarks.entry(source.into()).or_default();
        let failed = match reading {
            Ok((cursor, rows, failed)) => {
                bookmark.cursor = cursor;
                events.extend(rows);
                failed
            }
            Err(_) => true,
        };
        bookmark.failures = if failed {
            bookmark.failures.saturating_add(1)
        } else {
            0
        };
        if bookmark.failures == 3 {
            let mut event = Event::new(source, "source_unavailable", json!({"failed_scans":3}));
            event.urgent = true;
            events.push(event);
        }
    }
    journal::commit(directory, state.bytes, &mut next, &events)
        .map_err(|error| format!("shadow journal: {error}"))?;
    *state = next;
    Ok(())
}

const USAGE: &str = "usage: plangraph state wait --role ROLE [--once] | state wake --role ROLE";

/// Resolve the configuration used by this collector invocation.
fn config_path(home: &std::path::Path, env: &Env, role: &str) -> PathBuf {
    env.get("PLANGRAPH_STATE_CONFIG").map_or_else(
        || pg_worker_core::shadow_follow::config_path(home, role),
        PathBuf::from,
    )
}

/// Read and validate the role's shadow configuration.
fn load_config(config_path: &std::path::Path, role: &str) -> Result<Config> {
    let config: Config = serde_json::from_slice(
        &std::fs::read(config_path).map_err(|_| "shadow configuration unavailable")?,
    )
    .map_err(|_| "invalid shadow configuration")?;
    if config.role != *role
        || config.principal.is_empty()
        || !pg_worker_core::turn_budget::safe_name(&config.session_id)
        || config.transcript.file_stem().and_then(|stem| stem.to_str()) != Some(&config.session_id)
        || config.lease_margin_seconds <= 0
        || config.lease_margin_seconds > 86400
        || !(60..=86400).contains(&config.wake_interval_seconds)
        || !github::valid_repo(&config.github_repo)
        || chrono::DateTime::parse_from_rfc3339(&config.github_since).is_err()
        || !local::sha(&config.decision_base)
    {
        return Err("shadow role or source configuration invalid".into());
    }
    Ok(config)
}

/// Follow the launch record, including sessions the watchdog adopts after launch.
fn follow_session(
    config: &Config,
    path: &std::path::Path,
    home: &std::path::Path,
    state_dir: &std::path::Path,
) -> Option<Config> {
    use pg_worker_core::shadow_follow;
    let fresh = load_config(path, &config.role).ok()?;
    let (session_id, transcript) =
        if let Some((session_id, cwd)) = shadow_follow::launch_session(state_dir, &config.role) {
            let transcript = shadow_follow::transcript_for(home, &session_id, &cwd);
            if session_id != fresh.session_id || transcript != fresh.transcript {
                if let Err(error) = shadow_follow::follow_session(path, home, &session_id, &cwd) {
                    eprintln!("state: role configuration not updated: {error}");
                }
            }
            (session_id, transcript)
        } else {
            let transcript = if fresh.transcript.is_file() {
                fresh.transcript
            } else {
                shadow_follow::find_transcript(home, &fresh.session_id).unwrap_or(fresh.transcript)
            };
            (fresh.session_id, transcript)
        };
    (session_id != config.session_id || transcript != config.transcript).then(|| Config {
        session_id,
        transcript,
        ..config.clone()
    })
}

pub fn run(home: &std::path::Path, env: &Env, args: &[String]) -> Result<()> {
    let [verb, role_flag, role, rest @ ..] = args else {
        return Err(USAGE.into());
    };
    if role_flag != "--role" || !pg_worker_core::turn_budget::safe_name(role) {
        return Err(USAGE.into());
    }
    match (verb.as_str(), rest) {
        ("wait", []) => collect(home, env, role, false),
        ("wait", [once]) if once == "--once" => collect(home, env, role, true),
        ("wake", []) => {
            let config = load_config(&config_path(home, env, role), role)?;
            let wake = wake::check(
                &config.directory.join(role),
                chrono::Utc::now().timestamp(),
                config.wake_interval_seconds,
            )
            .map_err(|error| format!("shadow wake: {error}"))?;
            println!("{}", wake::line(wake.as_ref()));
            Ok(())
        }
        _ => Err(USAGE.into()),
    }
}

fn collect(home: &std::path::Path, env: &Env, role: &str, once: bool) -> Result<()> {
    let config_path = config_path(home, env, role);
    let config = load_config(&config_path, role)?;
    let keeper = Arc::new(crate::keeper_events::Client::new(env)?);
    sources::authorize(&config, &keeper)?;
    let directory = config.directory.join(role);
    pg_worker_core::run::record_io::ensure_private_dir(&directory)
        .map_err(|_| "cannot create role shadow directory")?;
    let _lock = crate::atomic::lock(&directory.join("bookmark.json"))
        .map_err(|_| "shadow collector already active or directory unavailable")?;
    let mut state =
        journal::load(&directory).map_err(|error| format!("shadow journal: {error}"))?;
    let state_dir = pg_worker_core::shadow_follow::state_dir(
        home,
        env.get("ROUTING_STATE_DIR").map(String::as_str),
    );
    let repo = env
        .get("PLANGRAPH_REPO")
        .map_or_else(|| home.join("code/plangraph"), PathBuf::from);
    let mut config = Arc::new(config);
    let mut pending = SourceReads::new();
    loop {
        let started = Instant::now();
        if let Some(followed) = follow_session(&config, &config_path, home, &state_dir) {
            pending.remove("transcript");
            config = Arc::new(followed);
        }
        if let Err(error) = quota_file::refresh(
            &config.quota,
            env,
            &repo,
            chrono::Utc::now().timestamp(),
            started + Duration::from_secs(10),
        ) {
            eprintln!("state: {role} quota refresh: {error}");
        }
        scan(&config, &keeper, &mut state, &directory, &mut pending)?;
        if once {
            return Ok(());
        }
        std::thread::sleep(Duration::from_secs(60).saturating_sub(started.elapsed()));
    }
}

#[cfg(test)]
fn fixture(root: &std::path::Path) -> Config {
    serde_json::from_value(json!({
        "role":"routing", "principal":"routing-reader", "directory":root,
        "inbox":root.join("inbox"), "transcript":root.join("session.jsonl"),
        "session_id":"session", "data_repo":root, "decision_base":"a".repeat(40),
        "github_repo":"example/demo", "github_since":"2026-01-01T00:00:00Z",
        "quota":root.join("quota.json"), "item_keys":["demo:A"],
        "lease_margin_seconds":600
    }))
    .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rewritten_role_config_moves_the_collector_to_the_new_session() {
        let dir = tempfile::tempdir().unwrap();
        let old = fixture(dir.path());
        let path = dir.path().join("routing.json");
        let write = |session: &str, transcript: &std::path::Path| {
            let mut doc = json!({
                "role":"routing", "principal":"routing-reader", "directory":dir.path(),
                "inbox":dir.path().join("inbox"), "transcript":transcript, "session_id":session,
                "data_repo":dir.path(), "decision_base":"a".repeat(40),
                "github_repo":"example/demo", "github_since":"2026-01-01T00:00:00Z",
                "quota":dir.path().join("quota.json"), "item_keys":["demo:A"],
                "lease_margin_seconds":600
            });
            doc["principal"] = json!("other-principal-after-start");
            std::fs::write(&path, doc.to_string()).unwrap();
        };
        let state = dir.path().join("state");
        write("session", &dir.path().join("session.jsonl"));
        assert!(follow_session(&old, &path, dir.path(), &state).is_none());
        let moved = dir.path().join(".claude/projects/-elsewhere");
        std::fs::create_dir_all(&moved).unwrap();
        std::fs::write(moved.join("next-2.jsonl"), "").unwrap();
        write("next-2", &dir.path().join("gone/next-2.jsonl"));
        let followed = follow_session(&old, &path, dir.path(), &state).unwrap();
        assert_eq!(followed.session_id, "next-2");
        assert_eq!(followed.transcript, moved.join("next-2.jsonl"));
        assert_eq!(
            followed.principal, "routing-reader",
            "authorization is not re-read"
        );
        write("../bad", &dir.path().join("x/../bad.jsonl"));
        assert!(follow_session(&old, &path, dir.path(), &state).is_none());
    }

    #[test]
    fn a_replacement_adopted_later_reaches_the_collector_through_the_launch_record() {
        let dir = tempfile::tempdir().unwrap();
        let old = fixture(dir.path());
        let path = dir.path().join("routing.json");
        // The role file still names the old session: the launcher could not resolve the new one.
        let mut doc = json!({
            "role":"routing", "principal":"routing-reader", "directory":dir.path(),
            "inbox":dir.path().join("inbox"), "transcript":dir.path().join("session.jsonl"),
            "session_id":"session", "data_repo":dir.path(), "decision_base":"a".repeat(40),
            "github_repo":"example/demo", "github_since":"2026-01-01T00:00:00Z",
            "quota":dir.path().join("quota.json")
        });
        doc["item_keys"] = json!(["demo:A"]);
        std::fs::write(&path, doc.to_string()).unwrap();
        let state = dir.path().join("state");
        std::fs::create_dir_all(state.join("launch")).unwrap();
        let record = state.join("launch/routing.json");
        std::fs::write(&record, r#"{"session_id":null,"cwd":"/work/b"}"#).unwrap();
        assert!(follow_session(&old, &path, dir.path(), &state).is_none());
        // The watchdog adopts the replacement and commits it to the launch record.
        std::fs::write(&record, r#"{"session_id":"adopted-3","cwd":"/work/b"}"#).unwrap();
        let followed = follow_session(&old, &path, dir.path(), &state).unwrap();
        assert_eq!(followed.session_id, "adopted-3");
        let adopted = dir.path().join(".claude/projects/-work-b/adopted-3.jsonl");
        assert_eq!(followed.transcript, adopted);
        // The role file on disk carries both fields, so a restarted collector reads them too.
        let disk: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(disk["session_id"], "adopted-3");
        assert_eq!(disk["transcript"], json!(adopted));
        assert_eq!(disk["principal"], "routing-reader");
    }
}
