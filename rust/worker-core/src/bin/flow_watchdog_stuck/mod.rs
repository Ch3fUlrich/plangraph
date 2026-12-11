use pg_worker_core::host_idle::Capacity;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs, io, path::Path};

#[derive(PartialEq, Eq, Deserialize, Serialize)]
struct IdleEpisode {
    since: u64,
    last_observed: u64,
}

/// Alert on sustained idle capacity using the timestamp of the resource snapshot.
pub(super) fn writer_host_idle_alerts(
    dir: &Path,
    sample: Option<(u64, &[Capacity])>,
) -> io::Result<Vec<super::Alert>> {
    const IDLE_LIMIT_S: u64 = 15 * 60;
    // The service runs every five minutes. Longer gaps cannot witness an idle interval.
    const MAX_SAMPLE_GAP_S: u64 = 10 * 60;
    let path = dir.join("writer-host-idle.json");
    let previous: BTreeMap<String, IdleEpisode> = match fs::read(&path) {
        Ok(data) => serde_json::from_slice(&data)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => BTreeMap::new(),
        Err(error) => return Err(error),
    };
    let mut current = BTreeMap::new();
    let mut alerts = Vec::new();
    if let Some((at, rows)) = sample {
        for row in rows.iter().filter(|row| !row.has_writer) {
            let since = previous
                .get(&row.host)
                .filter(|episode| {
                    episode.since <= episode.last_observed
                        && (at.saturating_sub(MAX_SAMPLE_GAP_S)..=at)
                            .contains(&episode.last_observed)
                })
                .map_or(at, |episode| episode.since);
            current.insert(
                row.host.clone(),
                IdleEpisode {
                    since,
                    last_observed: at,
                },
            );
            if at - since > IDLE_LIMIT_S {
                let host = &row.host;
                alerts.push(super::Alert {
                    active: format!("writer-host-idle {host} since={since}"),
                    message: format!(
                        "writer-host-idle {host} idle_seconds={} slots={} ready={}",
                        at - since,
                        row.slots,
                        row.ready
                    ),
                    recipient: None,
                });
            }
        }
    }
    if current != previous {
        super::atomic(&path, &serde_json::to_string(&current)?)?;
    }
    Ok(alerts)
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    lapsed_leases: Vec<Row>,
    ordered_items: Vec<Row>,
    ready_owners: Vec<Row>,
    idle_capacity: Vec<Row>,
    go_requests: Vec<Row>,
    merged_reviews: Vec<Row>,
}

#[derive(Deserialize)]
struct Row {
    item: String,
    owner: String,
    age_minutes: u64,
    #[serde(default)]
    open_lane: bool,
    #[serde(default)]
    unclaimed: bool,
    #[serde(default)]
    no_live_session: bool,
    #[serde(default)]
    capacity_available: bool,
    #[serde(default)]
    unanswered: bool,
    #[serde(default)]
    in_review: bool,
}

impl Snapshot {
    pub fn messages(&self) -> Vec<String> {
        type Rule<'a> = (&'static str, &'a [Row], u64, fn(&Row) -> bool);
        let rules: [Rule<'_>; 6] = [
            ("lapsed-lease", &self.lapsed_leases, 30, |r| r.open_lane),
            ("ordered-unclaimed", &self.ordered_items, 120, |r| {
                r.unclaimed
            }),
            ("owner-no-session", &self.ready_owners, 60, |r| {
                r.no_live_session
            }),
            ("idle-capacity", &self.idle_capacity, 30, |r| {
                r.capacity_available
            }),
            ("unanswered-go-req", &self.go_requests, 60, |r| r.unanswered),
            ("merged-review-open", &self.merged_reviews, 360, |r| {
                r.in_review
            }),
        ];
        let mut messages = Vec::new();
        for (name, rows, threshold, eligible) in rules {
            for row in rows {
                if row.age_minutes > threshold && eligible(row) {
                    let message = format!(
                        "{name} item={} owner={}",
                        serde_json::to_string(&row.item).unwrap(),
                        serde_json::to_string(&row.owner).unwrap()
                    );
                    if !messages.contains(&message) {
                        messages.push(message);
                    }
                }
            }
        }
        messages.sort();
        messages
    }
}
