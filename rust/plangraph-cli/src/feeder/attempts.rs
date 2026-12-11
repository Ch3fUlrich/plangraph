//! One read of the Keeper's ended attempts for feeder admission.
use super::{same_host, Policy, Transport};
use serde_json::Value;

#[derive(Clone, Debug, Default)]
pub struct Fleet {
    pub known: bool,
    pub error: Option<String>,
    pub host_recent: Vec<String>,
    pub host_ok_24h: usize,
}

fn unavailable(error: String) -> Fleet {
    Fleet {
        known: true,
        error: Some(error),
        ..Fleet::default()
    }
}

pub(super) fn read(keeper: &dyn Transport, host: &str, policy: &Policy, now: i64) -> Fleet {
    match keeper.call("attempts?fmt=json&since=1d", None) {
        Ok(rows) => reduce(&rows, host, policy, now),
        Err(error) => unavailable(error),
    }
}

fn reduce(rows: &Value, host: &str, policy: &Policy, now: i64) -> Fleet {
    let Some(rows) = rows.as_array() else {
        return unavailable("keeper attempts response must be an array".into());
    };
    let stamp = |value: &Value| chrono::DateTime::parse_from_rfc3339(value.as_str()?).ok();
    let mut recent: Vec<_> = rows
        .iter()
        .filter_map(|row| {
            if row["role"] != "implement" || !same_host(row["host"].as_str()?, host, policy) {
                return None;
            }
            let started = stamp(&row["started_at"])?;
            let ended = stamp(&row["ended_at"])?;
            let class = row["exit_class"]
                .as_str()
                .filter(|class| !class.is_empty())?;
            (started <= ended && (now.saturating_sub(86_400)..=now).contains(&ended.timestamp()))
                .then_some((ended, started, class))
        })
        .collect();
    recent.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    Fleet {
        known: true,
        error: None,
        host_ok_24h: recent.iter().filter(|(_, _, class)| *class == "ok").count(),
        host_recent: recent
            .into_iter()
            .take(policy.barren_window_runs.min(50))
            .map(|(_, _, class)| class.to_owned())
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::feeder::{refusals, HostFacts};
    use serde_json::json;

    const HOST: &str = "alder.build.example";
    const ALIAS: &str = "alder-worker";

    #[test]
    fn host_attempts_reduce_to_recent_classes_and_ok_count() {
        let mut p = Policy::default();
        p.host_aliases.insert(ALIAS.into(), HOST.into());
        p.barren_window_runs = 2;
        let now = 1_800_000_000;
        let at = |age| {
            chrono::DateTime::from_timestamp(now - age, 0)
                .unwrap()
                .to_rfc3339()
        };
        let row = |host, role, started_at, ended_at, exit_class| {
            json!({"host":host,"role":role,"started_at":started_at,
                   "ended_at":ended_at,"exit_class":exit_class})
        };
        let rows = json!([
            row(HOST, "implement", at(400), Some(at(301)), "ok"),
            row(ALIAS, "implement", at(300), Some(at(200)), "worker_crash"),
            row(HOST, "implement", at(200), Some(at(100)), "timeout"),
            row(HOST, "implement", at(100), None, "ok"),
            row(
                "birch.build.example",
                "implement",
                at(100),
                Some(at(90)),
                "ok"
            ),
            row(HOST, "review", at(100), Some(at(80)), "ok"),
            row(HOST, "implement", at(90_001), Some(at(90_000)), "ok"),
            row(HOST, "implement", at(50), Some(at(-1)), "ok")
        ]);
        let fleet = reduce(&rows, HOST, &p, now);
        assert_eq!(fleet.host_recent, ["timeout", "worker_crash"]);
        assert_eq!(fleet.host_ok_24h, 1);
    }

    fn policy() -> Policy {
        Policy {
            max_writers: [(HOST.into(), 5)].into(),
            ..Policy::default()
        }
    }

    fn facts(fleet: Fleet) -> HostFacts {
        let mut f: HostFacts = serde_json::from_value(json!({
            "host":HOST,"free_ram_bytes":8000000000u64,"free_disk_bytes":20000000000u64,
            "observed_at":1000,"now":1000,"quota_remaining_percent":80
        }))
        .unwrap();
        f.fleet = fleet;
        f
    }

    #[test]
    fn barren_rate_refusals_follow_the_host_history() {
        let mut f = facts(Fleet {
            known: true,
            host_recent: ["ok", "timeout", "timeout", "worker_crash", "ok", "timeout"]
                .map(str::to_owned)
                .to_vec(),
            host_ok_24h: 2,
            ..Fleet::default()
        });
        assert_eq!(refusals(&f, &policy(), None), ["barren_rate:4/6"]);
        f.fleet.host_recent[1] = "ok".into();
        assert!(refusals(&f, &policy(), None).is_empty());
    }

    #[test]
    fn an_unreadable_attempt_list_refuses_admission() {
        struct Offline;
        impl Transport for Offline {
            fn call(&self, verb: &str, body: Option<Value>) -> Result<Value, String> {
                assert_eq!(verb, "attempts?fmt=json&since=1d");
                assert!(body.is_none());
                Err("offline".into())
            }
        }
        let p = policy();
        let fleet = read(&Offline, HOST, &p, 1000);
        assert_eq!(refusals(&facts(fleet), &p, None), ["attempts_unavailable"]);
    }
    /// A host with no recent success waits for its first writer before admitting another.
    #[test]
    fn canary_waits_for_a_successful_writer_before_fanout() {
        let mut facts = facts(Fleet {
            known: true,
            ..Fleet::default()
        });
        let policy = policy();
        assert!(refusals(&facts, &policy, None).is_empty());
        facts.running_writers = 1;
        assert_eq!(refusals(&facts, &policy, None), ["canary_in_progress"]);
        facts.fleet.host_ok_24h = 1;
        assert!(refusals(&facts, &policy, None).is_empty());
    }
}
