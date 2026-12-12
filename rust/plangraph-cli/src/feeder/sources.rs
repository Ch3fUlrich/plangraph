use super::adapters::{output, spawner_listing, Env, Keeper, Transport};
use super::deadline::{check_work, work_deadline};
use super::lanes;
use super::*;
use pg_worker_core::work_disks;
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
pub(super) fn read_json(path: &Path) -> Result<Value, String> {
    serde_json::from_str(&fs::read_to_string(path).map_err(|_| "JSON file unreadable")?)
        .map_err(|_| "invalid JSON file".into())
}
pub(super) fn host_override(env: &Env) -> Option<&str> {
    env.get("PLANGRAPH_HOST_NAME")
        .map(String::as_str)
        .filter(|host| !host.trim().is_empty())
}

pub(super) fn registry_policy(home: &Path, p: &mut Policy) -> Result<Option<String>, String> {
    let path = home.join(".config/plangraph/hosts.json");
    let r = match read_json(&path) {
        Ok(r) => r,
        Err(_) if !path.exists() => return Ok(None),
        Err(e) => return Err(e),
    };
    for host in r["hosts"].as_array().ok_or("invalid host registry")? {
        let id = host["id"]
            .as_str()
            .ok_or("invalid registry host id")?
            .to_ascii_lowercase();
        p.host_aliases.entry(id.clone()).or_insert(id.clone());
        if let Some(aliases) = host["aliases"].as_array() {
            for a in aliases {
                p.host_aliases
                    .entry(
                        a.as_str()
                            .ok_or("invalid registry alias")?
                            .to_ascii_lowercase(),
                    )
                    .or_insert(id.clone());
            }
        }
    }
    Ok(r["self"]
        .as_str()
        .filter(|host| !host.trim().is_empty())
        .map(str::to_owned))
}
// Older run producers stored the identity only in the launch card.
fn read_runs(data: &Value) -> Result<Vec<Run>, String> {
    let rows = data.get("runs").ok_or("ps missing runs")?;
    let mut runs: Vec<Run> =
        serde_json::from_value(rows.clone()).map_err(|_| "invalid runs JSON")?;
    for (run, row) in runs.iter_mut().zip(rows.as_array().expect("decoded runs")) {
        if run.leg_id.is_empty() {
            run.leg_id = row["chosen_leg"]["id"]
                .as_str()
                .or_else(|| row["leg"].as_str())
                .or_else(|| row["plan"]["static_v0"].as_str())
                .or_else(|| (row["run_kind"] == "native-codex").then_some("native-codex"))
                .unwrap_or_default()
                .into();
        }
        if run.item_key.is_empty() {
            run.item_key = row["card"]["item_key"].as_str().unwrap_or("").into();
        }
        if run.item_keys.is_empty() {
            run.item_keys =
                serde_json::from_value(row["card"]["item_keys"].clone()).unwrap_or_default();
        }
        if lanes::is_fleet_row(row) && row["lane_card"] != true {
            // Registration can reach ps before fleet-launch publishes its session record.
            let card = std::mem::take(&mut run.item_key);
            let keys = lanes::item_keys(&card)
                .into_iter()
                .map(str::to_owned)
                .chain(std::mem::take(&mut run.item_keys));
            let mut seen = BTreeSet::new();
            let mut keys = keys.filter(|key| seen.insert(key.clone()));
            run.item_key = keys.next().unwrap_or_default();
            run.item_keys = keys.collect();
        }
    }
    Ok(runs)
}
fn decode_runs(
    data: &Value,
    ready: &Value,
    snapshot: &Value,
    receipts: &[Value],
) -> Result<Vec<Run>, String> {
    let mut runs = read_runs(data)?;
    let rows = data["runs"].as_array().expect("decoded runs");
    for (run, row) in runs.iter_mut().zip(rows).filter(|(run, _)| run.active()) {
        if let Some(receipt) = receipts
            .iter()
            .find(|v| v["run_id"].as_str() == Some(&run.run_id) && !run.run_id.is_empty())
        {
            if run.item_key.is_empty() {
                run.item_key = receipt["item_key"].as_str().unwrap_or("").into();
            }
            if run.item_keys.is_empty() {
                run.item_keys =
                    serde_json::from_value(receipt["item_keys"].clone()).unwrap_or_default();
            }
            if run.host.is_empty() {
                run.host = receipt["host"].as_str().unwrap_or("").into();
            }
            if run.started.is_none() {
                run.started = receipt["started"].as_f64();
            }
        }
        if !run.writer() {
            continue;
        }
        // Unknown scope consumes host capacity through apply_facts; it cannot
        // establish a project/file conflict with every candidate in the fleet.
        if run.item_key.is_empty() {
            continue;
        }
        if run.host.is_empty() {
            return Err("unknown_writer_host".into());
        }
        if !run.item_key.starts_with("plangraph:") {
            continue;
        }
        let find = |key: &str| {
            [ready, snapshot]
                .iter()
                .flat_map(|r| {
                    ["items", "in_progress", "needs_reconcile"]
                        .into_iter()
                        .filter_map(move |k| r.get(k).and_then(Value::as_array))
                        .flatten()
                })
                .find(|i| i["key"].as_str() == Some(key))
        };
        let lane = row["lane_card"] == true || lanes::is_fleet_row(row);
        // A hand lane can list items absent from the keeper's current response. It
        // still holds those keys, and any other members can supply their file scope.
        run.files.clear();
        for key in std::iter::once(&run.item_key).chain(&run.item_keys) {
            match find(key) {
                Some(member) => run.files.extend(decode_task(member)?.files),
                None if lane => {}
                None => return Err("writer_item_missing".into()),
            }
        }
        let mut seen = BTreeSet::new();
        run.files.retain(|file| seen.insert(file.clone()));
    }
    Ok(runs)
}

fn merge_hand_lanes(data: &mut Value, home: &Path, env: &Env) -> Result<(), String> {
    let rows = data["runs"].as_array().ok_or("ps missing runs")?;
    let listed = rows
        .iter()
        .filter_map(|row| row["run_id"].as_str().map(str::to_owned))
        .collect();
    let sessions = lanes::sessions_dir(home, env);
    lanes::mark_lane_cards(data, &lanes::lane_cards(&sessions));
    let roster_failure = std::cell::Cell::new(None);
    let extra = lanes::live_lane_runs(&lanes::Evidence {
        sessions: &sessions,
        jobs: &lanes::jobs_dir(home, env),
        now: std::time::SystemTime::now(),
        listed: &listed,
        roster: &|| {
            lanes::claude_roster(env).unwrap_or_else(|expired| {
                roster_failure.set(Some(expired));
                None
            })
        },
        pid_alive: &lanes::pid_alive,
    });
    if let Some(expired) = roster_failure.into_inner() {
        return Err(expired.into());
    }
    check_work()?;
    data["runs"]
        .as_array_mut()
        .expect("checked runs")
        .extend(extra);
    Ok(())
}

pub(super) fn runs(
    env: &Env,
    repo: &Path,
    ready: &Value,
    state: &Path,
    home: &Path,
    read_only: bool,
) -> Result<Vec<Run>, String> {
    let mut data = output(spawner_listing(env, repo))?;
    merge_hand_lanes(&mut data, home, env)?;
    // Snapshot is the existing API with full persisted notes, including claimed
    // items. Show omits note; brief only includes its final line and truncates it.
    let raw = read_runs(&data)?;
    check_work()?;
    let receipts = super::receipts::associations(
        state,
        data["runs"].as_array().expect("decoded runs"),
        read_only,
        &Keeper { env },
    )?;
    check_work()?;
    let need_snapshot = raw
        .iter()
        .any(|r| r.writer() && (r.item_key.starts_with("plangraph:") || r.item_key.is_empty()));
    let snapshot = if need_snapshot {
        Keeper { env }.call("snapshot?fmt=json", None)?
    } else {
        json!({"items":[]})
    };
    decode_runs(&data, ready, &snapshot, &receipts)
}
#[allow(clippy::too_many_arguments)]
fn apply_facts(
    mut f: HostFacts,
    runs: &[Run],
    p: &Policy,
    now: i64,
    off: bool,
    local: Option<&str>,
    quota: Option<&Value>,
) -> Result<HostFacts, String> {
    if local.is_some_and(|local| !same_host(local, &f.host, p)) {
        return Err("facts_host_mismatch".into());
    }
    f.now = now;
    f.kill_switch = off;
    f.running_writers = runs
        .iter()
        .filter(|r| r.writer() && same_host(&r.host, &f.host, p))
        .count();
    let unmeasured = runs
        .iter()
        .filter(|r| {
            r.writer()
                && same_host(&r.host, &f.host, p)
                && r.started.is_none_or(|at| at >= f.observed_at as f64)
        })
        .count() as u64;
    f.free_ram_bytes = f
        .free_ram_bytes
        .saturating_sub(p.ram_per_run_bytes.saturating_mul(unmeasured));
    if let Some(rows) = quota {
        f.quota_remaining_percent = super::quota::remaining(rows, now, p.quota_max_age_seconds);
    }
    Ok(f)
}
pub(super) type LocalQuota = fn(&Env, &Path) -> Result<Value, String>;

#[allow(clippy::too_many_arguments)]
pub(super) fn facts(
    env: &Env,
    repo: &Path,
    mut f: HostFacts,
    runs: &[Run],
    home: &Path,
    p: &Policy,
    local: Option<&str>,
    now: i64,
    off: bool,
    read_quota: LocalQuota,
) -> Result<(FactsOutcome, Vec<Value>), String> {
    check_work()?;
    let mounts = work_disks::worktree_disk_with(
        env.get(work_disks::WORKTREE_MOUNTS).map(OsStr::new),
        env.get("PLANGRAPH_DISK_MIN_FREE_PERCENT").map(OsStr::new),
        |mount| {
            work_disks::mounted_space_before(
                mount,
                work_deadline(),
                env.get("PATH").map(OsStr::new),
            )
        },
    );
    check_work()?;
    f.free_disk_bytes = disk_limit(f.free_disk_bytes, mounts)?;
    let center = env
        .get("PLANGRAPH_QUOTA_FACTS")
        .filter(|path| !path.is_empty())
        .map_or_else(
            || home.join(".config/plangraph/quota-facts.json"),
            PathBuf::from,
        );
    let local_rows = read_quota(env, repo);
    check_work()?;
    let rows = quota::rows_for_host(
        local_rows.ok(),
        f.quota_remaining_percent,
        &center,
        now,
        p.quota_facts_max_age_seconds,
        p.quota_max_age_seconds,
    );
    let windows = rows
        .as_ref()
        .ok()
        .and_then(Option::as_ref)
        .map_or_else(Vec::new, |rows| {
            super::pool::pool_use_samples(
                rows,
                "codex",
                i128::from(now) * 1_000_000_000,
                p.quota_max_age_seconds,
            )
        });
    finish_facts(f, runs, p, now, off, host_override(env).or(local), rows)
        .map(|outcome| (outcome, windows))
}

/// Quota can refuse admission while the sampled capacity is still usable for diagnostics.
#[derive(Debug)]
pub(super) enum FactsOutcome {
    Ready(HostFacts),
    QuotaStale { reason: String, facts: HostFacts },
}

fn finish_facts(
    sample: HostFacts,
    runs: &[Run],
    policy: &Policy,
    now: i64,
    off: bool,
    local: Option<&str>,
    quota: Result<Option<Value>, quota::StaleQuota>,
) -> Result<FactsOutcome, String> {
    match quota {
        Ok(rows) => apply_facts(sample, runs, policy, now, off, local, rows.as_ref())
            .map(FactsOutcome::Ready),
        Err(quota::StaleQuota(reason)) => {
            let facts = apply_facts(sample, runs, policy, now, off, local, None)?;
            Ok(FactsOutcome::QuotaStale { reason, facts })
        }
    }
}

fn disk_limit(
    reported: u64,
    work_disk: std::io::Result<Option<(PathBuf, pg_worker_core::disk_runtime::DiskSpace)>>,
) -> Result<u64, String> {
    let disk = work_disk.map_err(|error| error.to_string())?;
    Ok(disk.map_or(reported, |(_, space)| reported.min(space.free)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_spawner_row_holding_the_whole_card_is_split_into_its_keys() {
        let data = json!({"runs":[{
            "run_id":"fleet-run", "host":"dell", "status":"running", "role":"implement",
            "run_kind":"fleet-session", "item_key":"lane/one plangraph:ALPHA-1, plangraph:BETA-1",
        }]});
        let ready = json!({"items":[
            {"key":"plangraph:ALPHA-1","files":["src/a.rs"]},
            {"key":"plangraph:NEW-1","files":["src/n.rs"]},
            {"key":"plangraph:BETA-2","files":["src/b.rs"]},
        ]});
        let runs = decode_runs(&data, &ready, &json!({"items":[]}), &[]).unwrap();
        let run = &runs[0];
        assert!(run.holds("plangraph:ALPHA-1") && run.holds("plangraph:BETA-1"));
        assert_eq!(run.files, ["src/a.rs"]);
        assert_eq!(
            pick(&ready, &runs, &Policy::default()).unwrap().key,
            "plangraph:NEW-1"
        );
    }

    fn working_lane(home: &Path, card: &str) -> String {
        let env = Env::new();
        let sessions = lanes::sessions_dir(home, &env);
        let job = lanes::jobs_dir(home, &env).join("fixture-job");
        fs::create_dir_all(&sessions).unwrap();
        fs::create_dir_all(&job).unwrap();
        fs::write(job.join("state.json"), r#"{"state":"working"}"#).unwrap();
        let run_id = "run-fixture";
        let record = json!({"name":"writer","session_name":"writer-fixture",
            "host":"dell","run_id":run_id,"job_id":"fixture-job","card":card});
        fs::write(sessions.join("writer-fixture.json"), record.to_string()).unwrap();
        run_id.into()
    }

    #[test]
    fn hand_lanes_count_as_host_writers_and_every_key_of_their_card_is_held() {
        let fixture = tempfile::tempdir().unwrap();
        let id = working_lane(
            fixture.path(),
            "lane/one plangraph:ALPHA-1, plangraph:BETA-1",
        );
        let ready = json!({"items":[
            {"key":"plangraph:ALPHA-1","priority":10},
            {"key":"plangraph:BETA-1","priority":9},
            {"key":"plangraph:OTHER-1","priority":8},
        ]});
        let mut data = json!({"runs":[]});
        merge_hand_lanes(&mut data, fixture.path(), &Env::new()).unwrap();
        let runs = decode_runs(&data, &ready, &json!({"items":[]}), &[]).unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].run_id, id);
        assert_eq!(
            pick(&ready, &runs, &Policy::default()).unwrap().key,
            "plangraph:OTHER-1"
        );
        let policy = Policy::default();
        let sample: HostFacts = serde_json::from_value(json!({
            "host":"dell","free_ram_bytes":16000000000u64,"free_disk_bytes":20000000000u64,
            "quota_remaining_percent":70,"observed_at":1000
        }))
        .unwrap();
        let apply = |sample| apply_facts(sample, &runs, &policy, 1001, false, None, None).unwrap();
        let local = apply(sample.clone());
        assert_eq!(local.running_writers, 1);
        assert_eq!(local.free_ram_bytes, 12_000_000_000);
        assert_eq!(
            apply(HostFacts {
                host: "coding".into(),
                ..sample
            })
            .running_writers,
            0
        );
    }

    #[test]
    fn a_session_both_listed_by_the_spawner_and_recorded_is_counted_once() {
        let fixture = tempfile::tempdir().unwrap();
        let id = working_lane(
            fixture.path(),
            "lane/one plangraph:ALPHA-1, plangraph:BETA-1",
        );
        let mut data = json!({"runs":[{
            "run_id":id,"host":"dell","status":"running","role":"implement",
            "item_key":"lane/one plangraph:ALPHA-1, plangraph:BETA-1",
        }]});
        merge_hand_lanes(&mut data, fixture.path(), &Env::new()).unwrap();
        let empty = json!({"items":[]});
        let runs = decode_runs(&data, &empty, &empty, &[]).unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].run_id, id);
        assert!(runs[0].holds("plangraph:ALPHA-1") && runs[0].holds("plangraph:BETA-1"));
    }

    #[test]
    fn a_stale_quota_refusal_keeps_the_writers_and_ram_reservation_of_a_fresh_tick() {
        let sample: HostFacts = serde_json::from_value(json!({
            "host":"dell","free_ram_bytes":20000000000u64,
            "free_disk_bytes":20000000000u64,"observed_at":1000
        }))
        .unwrap();
        let runs = [Run {
            run_id: "run-recent".into(),
            started: Some(1200.0),
            host: "dell".into(),
            status: "running".into(),
            ..Run::default()
        }];
        let ready = Ok(Some(json!([{
            "provider":"codex:a","windowKey":"week","timestamp":1500,"remainingPct":70
        }])));
        let finish = |quota| {
            finish_facts(
                sample.clone(),
                &runs,
                &Policy::default(),
                1600,
                false,
                None,
                quota,
            )
            .unwrap()
        };
        let FactsOutcome::Ready(fresh) = finish(ready) else {
            panic!("fresh quota")
        };
        let FactsOutcome::QuotaStale {
            reason,
            facts: stale,
        } = finish(Err(quota::StaleQuota("quota_stale: fixture".into())))
        else {
            panic!("stale quota")
        };
        assert_eq!(reason, "quota_stale: fixture");
        assert_eq!(stale.running_writers, fresh.running_writers);
        assert_eq!(stale.free_ram_bytes, fresh.free_ram_bytes);
        assert_eq!(
            (stale.running_writers, stale.free_ram_bytes),
            (1, 16_000_000_000)
        );
        assert_eq!(fresh.quota_remaining_percent, Some(70.0));
    }

    #[test]
    fn feeder_reads_work_disk_settings_from_its_environment_file() {
        let fixture = tempfile::tempdir().unwrap();
        let mount = fixture.path().join("offline");
        let env_file = fixture.path().join("plangraph.env");
        let snapshot = fixture.path().join("facts.json");
        fs::write(
            &snapshot,
            r#"{"host":"fixture","free_ram_bytes":100,"free_disk_bytes":100,"observed_at":0}"#,
        )
        .unwrap();
        let sample = |percent| {
            fs::write(
                &env_file,
                format!(
                    "PLANGRAPH_WORKTREE_MOUNTS={}\nPLANGRAPH_DISK_MIN_FREE_PERCENT={percent}\n",
                    mount.display()
                ),
            )
            .unwrap();
            let env = crate::env::load(&env_file, std::iter::empty()).unwrap();
            facts(
                &env,
                fixture.path(),
                serde_json::from_value(read_json(&snapshot).unwrap()).unwrap(),
                &[],
                fixture.path(),
                &Policy::default(),
                None,
                1000,
                false,
                |_, _| panic!("disk failure must precede quota lookup"),
            )
            .expect_err("configured work disk must constrain the host facts")
        };
        assert_eq!(sample("bad"), "disk_low: invalid free percentage");
        let reason = sample("17");
        assert!(reason.starts_with("disk_low: no work mount meets 5 GiB and 17% free"));
        assert!(reason.contains(mount.to_str().unwrap()), "{reason}");
    }

    #[test]
    fn feeder_disk_limit_uses_the_tighter_sample_and_propagates_a_mount_refusal() {
        use pg_worker_core::disk_runtime::DiskSpace;
        assert_eq!(disk_limit(100, Ok(None)).unwrap(), 100);
        let sample = || {
            Ok(Some((
                PathBuf::from("fixture"),
                DiskSpace {
                    free: 80,
                    total: 200,
                },
            )))
        };
        assert_eq!(disk_limit(100, sample()).unwrap(), 80);
        assert_eq!(disk_limit(50, sample()).unwrap(), 50);
        let reason = "disk_low: no eligible work mount";
        assert_eq!(
            disk_limit(100, Err(std::io::Error::other(reason))).unwrap_err(),
            reason
        );
    }
    #[test]
    fn card_identity_and_unknown_scope_only_consume_their_host_slot() {
        let data = json!({"runs":[
            {"run_id":"legacy","host":"coding","role":"implement","status":"running",
             "item_key":null,"card":{"item_key":"plangraph:PATCH-A"}},
            {"run_id":"unknown","host":"dell","role":"implement","status":"running"},
            {"run_id":"explicit","host":"coding","role":"implement","status":"running",
             "item_key":"other:EXPLICIT","card":{"item_key":"plangraph:WRONG"}}
        ]});
        let snapshot = json!({"items":[{"key":"plangraph:PATCH-A",
            "note":"files: [\"src/shared.rs\"]"}]});
        let runs = decode_runs(&data, &json!({"items":[]}), &snapshot, &[]).unwrap();
        assert_eq!(runs[0].item_key, "plangraph:PATCH-A");
        assert_eq!(runs[0].files, ["src/shared.rs"]);
        assert_eq!(runs[2].item_key, "other:EXPLICIT");
        let ready = json!({"items":[{"key":"plangraph:PATCH-B","priority":9},
            {"key":"plangraph:BUILD-A","priority":1}]});
        let p = Policy::default();
        assert_eq!(pick(&ready, &runs, &p).unwrap().key, "plangraph:BUILD-A");
        let f: HostFacts = serde_json::from_value(json!({"host":"dell",
            "free_ram_bytes":12000000000u64,"free_disk_bytes":20000000000u64,
            "quota_remaining_percent":80,"observed_at":1000}))
        .unwrap();
        let local = apply_facts(f.clone(), &runs, &p, 1001, false, None, None).unwrap();
        assert_eq!(local.running_writers, 1);
        assert_eq!(local.free_ram_bytes, 8000000000);
        assert_eq!(admit(&local, &p), Admission::Admit);
        let full = Policy {
            max_writers: BTreeMap::from([("dell".into(), 1)]),
            ..p.clone()
        };
        assert_eq!(
            admit(&local, &full),
            Admission::Refuse("max_writers".into())
        );
        let elsewhere = HostFacts {
            host: "coding".into(),
            ..f
        };
        let remote = apply_facts(elsewhere, &runs, &p, 1001, false, None, None).unwrap();
        assert_eq!(remote.running_writers, 2);
        assert_eq!(admit(&remote, &p), Admission::Admit);
    }
    #[test]
    fn claimed_snapshot_notes_and_queued_associations_restore_scope() {
        let data = json!({"runs":[{"run_id":"run-a","item_key":null,"host":"dell","status":"queued","role":"implement"}]});
        let snapshot = json!({"items":[{"key":"plangraph:PATCH-A","state":"claimed","note":"files: [\"src/shared.rs\"]"}]});
        let receipts = vec![
            json!({"run_id":"run-a","item_key":"plangraph:PATCH-A","files":["src/shared.rs"]}),
        ];
        let rs = decode_runs(&data, &json!({"items":[]}), &snapshot, &receipts).unwrap();
        assert_eq!(rs[0].files, ["src/shared.rs"]);
        assert!(rs[0].writer());
        let unknown = decode_runs(&data, &json!({"items":[]}), &snapshot, &[]).unwrap();
        assert!(unknown[0].item_key.is_empty());
        assert!(unknown[0].writer());
        let ready =
            json!({"items":[{"key":"plangraph:OTHER","note":"files: [\"src/shared.rs\"]"}]});
        assert!(pick(&ready, &rs, &Policy::default()).is_none());
    }
    #[test]
    fn a_batch_run_holds_the_files_and_keys_of_every_member() {
        let data = json!({"runs":[{"run_id":"run-b","item_key":null,"host":"dell","status":"running","role":"implement"}]});
        let snapshot = json!({"items":[
            {"key":"plangraph:ALPHA-1","state":"claimed","note":"files: [\"src/a.rs\"]"},
            {"key":"plangraph:GAMMA-1","state":"claimed","note":"files: [\"src/g.rs\"]"}]});
        let receipts = vec![json!({"run_id":"run-b","item_key":"plangraph:ALPHA-1",
            "item_keys":["plangraph:ALPHA-1","plangraph:GAMMA-1"],"files":["src/a.rs","src/g.rs"]})];
        let runs = decode_runs(&data, &json!({"items":[]}), &snapshot, &receipts).unwrap();
        assert_eq!(
            runs[0].item_keys,
            ["plangraph:ALPHA-1", "plangraph:GAMMA-1"]
        );
        assert_eq!(runs[0].files, ["src/a.rs", "src/g.rs"]);
        let by_card = json!({"runs":[{"run_id":"run-c","item_key":null,"host":"dell","status":"running",
            "role":"implement","card":{"item_key":"plangraph:ALPHA-1","item_keys":["plangraph:ALPHA-1","plangraph:GAMMA-1"]}}]});
        let from_card = decode_runs(&by_card, &json!({"items":[]}), &snapshot, &[]).unwrap();
        assert_eq!(from_card[0].files, ["src/a.rs", "src/g.rs"]);
        // A member's file, and the member itself, are both excluded; unrelated work is not.
        let shares_member_file = json!({"key":"plangraph:DELTA-1","note":"files: [\"src/g.rs\"]"});
        let is_member = json!({"key":"plangraph:GAMMA-1","note":"files: [\"src/other.rs\"]"});
        let free = json!({"key":"plangraph:EPSILON-1","note":"files: [\"src/e.rs\"]"});
        for excluded in [shares_member_file, is_member] {
            let ready = json!({"items":[excluded]});
            assert!(
                pick(&ready, &runs, &Policy::default()).is_none(),
                "{excluded}"
            );
        }
        let ready = json!({"items":[free]});
        assert_eq!(
            pick(&ready, &runs, &Policy::default()).unwrap().key,
            "plangraph:EPSILON-1"
        );
    }
    #[test]
    fn corrupt_receipts_do_not_stall_and_only_live_ticks_prune_terminal_receipts() {
        let state = tempfile::tempdir().unwrap();
        let path = |name| {
            let dir = state.path().join(name);
            fs::create_dir(&dir).unwrap();
            dir.join("receipt.json")
        };
        let bad = path("launch-bad");
        fs::write(&bad, "{").unwrap();
        let legacy = path("launch-legacy");
        crate::atomic::write(&legacy, br#"{"run_id":"run-legacy","item_key":"p:A"}"#).unwrap();
        let done = path("launch-done");
        super::super::receipts::write_admission(
            &done,
            &json!({"run_id":"run-done","item_key":"p:B"}),
            &BTreeMap::from([("p:B".into(), 16)]),
        )
        .unwrap();
        let runs = [
            json!({"run_id":"run-legacy","role":"implement","status":"failed","ended":2.0,
                "exit_code":7,"reason":"no_commit: no new commit"}),
            json!({"run_id":"run-done","status":"completed"}),
        ];
        let keeper = Keeper { env: &Env::new() };
        assert!(
            super::super::receipts::associations(state.path(), &runs, true, &keeper)
                .unwrap()
                .is_empty()
        );
        assert!(done.exists() && legacy.exists());
        assert!(
            super::super::receipts::associations(state.path(), &runs, false, &keeper)
                .unwrap()
                .is_empty()
        );
        assert!(!done.exists() && !legacy.exists() && bad.exists());
    }
    #[test]
    fn finished_writers_without_identity_do_not_consume_capacity_or_ram() {
        let p = Policy::default();
        let f: HostFacts = serde_json::from_value(json!({"host":"dell",
            "free_ram_bytes":4000000000u64,"free_disk_bytes":20000000000u64,
            "quota_remaining_percent":80,"observed_at":1000}))
        .unwrap();
        let runs: Vec<Run> = ["stalled", "stalled_no_leg", "terminated_after_answer"]
            .into_iter()
            .map(|status| {
                serde_json::from_value(json!({"run_id":status,
                "host":"dell","role":"implement","status":status,
                "item_key":null,"started":null}))
                .unwrap()
            })
            .collect();
        let actual = apply_facts(f, &runs, &p, 1001, false, None, None).unwrap();
        assert_eq!(actual.running_writers, 0);
        assert_eq!(actual.free_ram_bytes, 4000000000);
        assert_eq!(admit(&actual, &p), Admission::Admit);
        assert!(pick(&json!({"items":[{"key":"p:A"}]}), &runs, &p).is_some());
    }
    #[test]
    fn reused_ram_sample_reserves_every_post_sample_writer() {
        let p = Policy::default();
        let f: HostFacts =
            serde_json::from_value(json!({"host":"dell","free_ram_bytes":8000000000u64,
            "free_disk_bytes":20000000000u64,"quota_remaining_percent":80,"observed_at":1000}))
            .unwrap();
        let a = Run {
            host: "dell".into(),
            item_key: "p:A".into(),
            run_id: "run-a".into(),
            role: "implement".into(),
            status: "running".into(),
            started: Some(1001.0),
            ..Run::default()
        };
        let one = apply_facts(
            f.clone(),
            std::slice::from_ref(&a),
            &p,
            1120,
            false,
            None,
            None,
        )
        .unwrap();
        assert_eq!(one.free_ram_bytes, 4000000000);
        assert_eq!(admit(&one, &p), Admission::Admit);
        let b = Run {
            run_id: "run-b".into(),
            started: Some(1121.0),
            ..a.clone()
        };
        let two = apply_facts(
            f.clone(),
            &[a.clone(), b.clone()],
            &p,
            1240,
            false,
            None,
            None,
        )
        .unwrap();
        assert_eq!(two.free_ram_bytes, 0);
        assert_eq!(admit(&two, &p), Admission::Refuse("ram".into()));
        let refreshed = HostFacts {
            observed_at: 1240,
            free_ram_bytes: 4000000000,
            ..f
        };
        let fresh = apply_facts(refreshed, &[a, b], &p, 1241, false, None, None).unwrap();
        assert_eq!(admit(&fresh, &p), Admission::Admit);
    }
    #[test]
    fn facts_use_real_flags_counts_aliases_and_quota_freshness() {
        let mut p = Policy::default();
        p.host_aliases.insert("box.example".into(), "dell".into());
        let f:HostFacts=serde_json::from_value(json!({"host":"dell","free_ram_bytes":8000000000u64,"free_disk_bytes":20000000000u64,
            "quota_remaining_percent":80,"observed_at":1000,"running_writers":0,"kill_switch":false})).unwrap();
        let r = Run {
            host: "box.example".into(),
            status: "running".into(),
            role: "implement".into(),
            ..Run::default()
        };
        let actual =
            apply_facts(f.clone(), &[r], &p, 1001, true, Some("box.example"), None).unwrap();
        assert_eq!(actual.running_writers, 1);
        assert_eq!(admit(&actual, &p), Admission::Refuse("kill_switch".into()));
        assert!(apply_facts(f.clone(), &[], &p, 1001, false, Some("other"), None).is_err());
        let stale = json!([{"provider":"codex","connection_id":"a","window_key":"day","created_at":1,"remaining_percentage":99}]);
        p.quota_max_age_seconds = 100;
        let actual = apply_facts(f, &[], &p, 1001, false, None, Some(&stale)).unwrap();
        assert_eq!(
            admit(&actual, &p),
            Admission::Refuse("provider_quota".into())
        );
    }
}
