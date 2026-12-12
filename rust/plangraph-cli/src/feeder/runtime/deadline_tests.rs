use super::super::deadline::DeadlineGuard;
use super::*;

struct DeadlineFixture<'a> {
    adapter: Adapters<'a, Keeper<'a>>,
    scenario: &'a str,
    phase: Option<DeadlineGuard>,
}

impl DeadlineFixture<'_> {
    /// Start the short window at the operation meant to hit it.
    fn arm(&mut self, launch_seconds: u64, hard_seconds: u64) -> Instant {
        assert!(self.phase.is_none(), "{} armed twice", self.scenario);
        let now = Instant::now();
        let work = now + Duration::from_secs(2);
        self.phase = Some(
            Deadlines {
                work,
                launch: now + Duration::from_secs(launch_seconds),
                hard: now + Duration::from_secs(hard_seconds),
            }
            .install(),
        );
        work
    }
}

impl Launch for DeadlineFixture<'_> {
    fn time_left(&self) -> bool {
        self.adapter.time_left()
    }

    fn claim(&mut self, key: &str) -> Result<u64, ClaimError> {
        if matches!(
            (self.scenario, key),
            ("claim", "plangraph:AAA-2") | ("next_claim", "plangraph:BBB-2")
        ) {
            self.arm(4, 8);
        }
        self.adapter.claim(key)
    }

    fn allocate_status(&mut self, wanted: &str) -> Result<String, String> {
        self.adapter.allocate_status(wanted)
    }

    fn rival(
        &mut self,
        key: &str,
        files: &[String],
        batch: &[String],
    ) -> Result<Option<String>, String> {
        if self.scenario == "fair" && key == "plangraph:AAA-1" {
            self.arm(4, 8);
        }
        self.adapter.rival(key, files, batch)
    }

    fn start(
        &mut self,
        card: &Value,
        brief: &str,
        claims: &BTreeMap<String, u64>,
    ) -> Result<Value, String> {
        self.start_with_ownership(card, brief, claims)
            .map_err(|(error, _)| error)
    }

    fn start_with_ownership(
        &mut self,
        card: &Value,
        brief: &str,
        claims: &BTreeMap<String, u64>,
    ) -> Result<Value, (String, bool)> {
        let work = match self.scenario {
            "launch" | "lookup" => Some(self.arm(4, 8)),
            "between" => Some(self.arm(12, 16)),
            _ => None,
        };
        let result = self.adapter.start_with_ownership(card, brief, claims);
        if let Some(work) = work {
            assert!(
                Instant::now() >= work,
                "{} did not cross the work deadline",
                self.scenario
            );
        }
        result
    }

    fn release(&mut self, key: &str, epoch: u64) -> Result<(), String> {
        self.adapter.release(key, epoch)
    }

    fn release_pending(&mut self, key: &str, epoch: u64, pending: u32) -> Result<(), String> {
        self.adapter.release_pending(key, epoch, pending)
    }
}

fn recorded_seed_release(log: &str) -> bool {
    serde_json::from_str::<Value>(log)
        .is_ok_and(|request| request == json!({"key":"plangraph:AAA-1","epoch":1}))
}

#[test]
fn release_record_requires_one_request_for_the_seed_epoch() {
    let valid = "{\"key\":\"plangraph:AAA-1\",\"epoch\":1}\n";
    assert!(recorded_seed_release(valid));
    assert!(!recorded_seed_release(&format!("{valid}{valid}")));
    assert!(!recorded_seed_release(&valid.replace("AAA-1", "AAA-2")));
    assert!(!recorded_seed_release(
        &valid.replace(r#""epoch":1"#, r#""epoch":2"#)
    ));
}

#[test]
fn deadline_compensates_before_launch_and_retains_after_spawn() {
    use pg_worker_core::executable_test_support::write_private_executable;

    for scenario in [
        "claim",
        "launch",
        "between",
        "next_claim",
        "fair",
        "malformed",
        "lookup",
    ] {
        let d = tempfile::tempdir().unwrap();
        let at = |name: &str| d.path().join(name);
        let script = |name: &str, body: &str| {
            write_private_executable(at(name), format!("#!/bin/sh\n{body}"));
        };
        script(
            "curl",
            r#"
    previous= data= verb=
    for arg do
      if [ "$previous" = --data ]; then data=$arg; fi
      case "$arg" in http://fixture.invalid/v1/*) verb=${arg##*/} ;; esac
      previous=$arg
    done
    printf '%s\n' "$verb" >> "$FIXTURE/calls" || exit 1
    case "$verb" in
      'snapshot?fmt=json')
        [ -z "$data" ] || exit 1
        if [ "$SCENARIO" = between ] && [ ! -f "$FIXTURE/reservation-started" ]; then
          : > "$FIXTURE/reservation-started"
          /bin/sleep 1.2
        fi
        if [ "$SCENARIO" = fair ] && [ -f "$FIXTURE/held-6" ]; then
          printf '202\n' > "$FIXTURE/held-2"
          /bin/sleep 20
        fi
        printf '{"items":[]}\n200' ;;
      'claim?fmt=json'|'release?fmt=json')
        action=${verb%%\?*}
        for expected in "$FIXTURE/$action"-*; do
          IFS= read -r body < "$expected" || exit 1
          [ "$body" = "$data" ] || continue
          epoch=${expected##*-}
          held="$FIXTURE/held-$epoch"
          if [ "$action" = claim ]; then
            if [ "$epoch" = 2 ] && { [ "$SCENARIO" = claim ] || [ "$SCENARIO" = next_claim ]; }; then /bin/sleep 8; fi
            printf '%s\n' "$epoch" > "$held" || exit 1
            printf '{"epoch":%s}\n200' "$epoch"
          else
            printf '%s\n' "$data" >> "$FIXTURE/released" || exit 1
            IFS= read -r current < "$held" || exit 1
            if [ "$current" != "$epoch" ]; then
              printf '{"error":"epoch_stale"}\n409'
              exit 0
            fi
            if [ "$SCENARIO" = fair ] && { [ "$epoch" = 1 ] || [ "$epoch" = 6 ]; }; then /bin/sleep 8; fi
            /bin/rm "$held" || exit 1
            printf '{}\n200'
          fi
          exit 0
        done
        exit 1 ;;
      *) exit 1 ;;
    esac
    "#,
        );
        script(
            "python3",
            r#"
    if [ "$1:$2:$3" = "-m:plangraph.spawner.cli:ps" ]; then
      printf 'lookup\n' >> "$FIXTURE/calls" || exit 1
      if [ "$SCENARIO" = lookup ]; then /bin/sleep 8; fi
      printf '{"runs":[]}'
      exit 0
    fi
    [ "$1:$2:$3" = "-m:plangraph.spawner.cli:spawn" ] || exit 1
    printf 'launch\n' >> "$FIXTURE/calls" || exit 1
    case "$SCENARIO" in
      launch) /bin/sleep 8; exit 1 ;;
      malformed) printf 'truncated receipt'; exit 0 ;;
      lookup) /bin/sleep 1.2; printf 'truncated receipt'; exit 0 ;;
      between) /bin/sleep 2.2 ;;
      fair|next_claim) ;;
      *) exit 1 ;;
    esac
    printf '%131072s{"status":"running","run_id":"fixture-run"}' ''
    "#,
        );
        fs::write(at("token"), "fixture-token").unwrap();
        let env = Env::from([
            ("PATH".into(), d.path().display().to_string()),
            ("SCENARIO".into(), scenario.into()),
            ("FIXTURE".into(), d.path().display().to_string()),
            ("PG_URL".into(), "http://fixture.invalid".into()),
            ("PG_TOKEN_FILE".into(), at("token").display().to_string()),
        ]);
        let adapter = Adapters {
            keeper: Keeper { env: &env },
            env: &env,
            repo: d.path().into(),
            state: d.path().into(),
            host: "dell".into(),
        };
        let facts: HostFacts = serde_json::from_value(json!({
            "host":"dell","free_ram_bytes":12000000000u64,"free_disk_bytes":20000000000u64,
            "quota_remaining_percent":80,"observed_at":1000,"now":1000
        }))
        .unwrap();
        let fair = scenario == "fair";
        let mut policy = Policy::default();
        let count = if fair || scenario == "launch" {
            policy.batch_max_items
        } else {
            2
        };
        assert_eq!(Policy::default().batch_max_items, 6);
        let mut items = Vec::new();
        let mut originals = Vec::new();
        for epoch in (1..=count).chain(fair.then_some(99)) {
            let key = match (scenario, epoch) {
                ("next_claim", 2) => "plangraph:BBB-2".into(),
                (_, 99) => "plangraph:PRE-1".into(),
                _ => format!("plangraph:AAA-{epoch}"),
            };
            items.push(json!({"key":key,"state":"open","priority":if epoch == 99 {99} else {10 - epoch as i64},
                    "files":[format!("src/{epoch}.rs")]}));
            let request = json!({"key":key,"epoch":epoch});
            fs::write(
                at(&format!("claim-{epoch}")),
                format!("{}\n", json!({"key":key})),
            )
            .unwrap();
            fs::write(at(&format!("release-{epoch}")), format!("{request}\n")).unwrap();
            if epoch != 99 {
                originals.push(request);
            }
        }
        if scenario == "next_claim" {
            policy.batch_max_items = 1;
        }
        let setup_limit = Instant::now() + Duration::from_secs(60);
        let _setup = Deadlines {
            work: setup_limit,
            launch: setup_limit,
            hard: setup_limit,
        }
        .install();
        let mut launch = DeadlineFixture {
            adapter,
            scenario,
            phase: None,
        };
        let repo = d.path().to_string_lossy();
        let started_at = Instant::now();
        let row = tick(
            &json!({"items":items}),
            &[],
            &facts,
            &policy,
            "rules",
            &repo,
            &repo,
            false,
            &mut launch,
        );
        let calls = fs::read_to_string(at("calls")).unwrap();
        let launch_count = calls.lines().filter(|line| *line == "launch").count();
        assert_eq!(
            launch_count,
            usize::from(scenario != "claim"),
            "{scenario}: {row}"
        );
        let lookups = calls.lines().filter(|line| *line == "lookup").count();
        assert_eq!(
            lookups,
            usize::from(matches!(scenario, "malformed" | "lookup")),
            "{row}"
        );
        if scenario == "lookup" {
            assert!(Instant::now() >= started_at + Duration::from_secs(2));
            assert!(
                Instant::now() < started_at + Duration::from_secs(8),
                "lookup exceeded the shared launch window"
            );
        }
        if matches!(scenario, "between" | "next_claim" | "fair") {
            assert_eq!(row["decision"], "spawned", "{row}");
            assert_eq!(row["started"][0]["run"]["run_id"], "fixture-run", "{row}");
            assert_eq!(row["slots"], 1, "{row}");
            if scenario != "between" {
                assert!(
                    row["stopped"].as_str().unwrap().contains("tick_deadline"),
                    "{row}"
                );
            }
        } else {
            assert_eq!(row["decision"], "refused", "{row}");
            assert_eq!(row["error"], true, "{row}");
            let reason = row["reason"].as_str().unwrap();
            assert!(
                reason.contains(if matches!(scenario, "malformed" | "lookup") {
                    "without a JSON run receipt"
                } else {
                    "tick_deadline"
                }),
                "{row}"
            );
            if scenario != "claim" {
                assert!(reason.contains("claims retained"), "{row}");
                for epoch in 1..=count {
                    assert_eq!(
                        fs::read_to_string(at(&format!("held-{epoch}")))
                            .unwrap()
                            .trim(),
                        epoch.to_string()
                    );
                }
            }
        }
        if fair {
            assert_eq!(row["started"][0]["item_key"], "plangraph:PRE-1");
            let records: Vec<Value> = fs::read_to_string(at("released"))
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            assert_eq!(records, originals);
            assert_eq!(fs::read_to_string(at("held-2")).unwrap(), "202\n");
            for epoch in 3..=5 {
                assert!(!at(&format!("held-{epoch}")).exists());
            }
            assert!(at("held-99").is_file());
            append_event(d.path(), &row).unwrap();
            let event: Value =
                serde_json::from_str(&fs::read_to_string(at("events.jsonl")).unwrap()).unwrap();
            for (epoch, error) in [
                (1, "tick_deadline"),
                (2, "item_refused:epoch_stale"),
                (6, "tick_deadline"),
            ] {
                assert!(event["skipped"].as_array().unwrap().contains(&json!({
                        "item_key":format!("plangraph:AAA-{epoch}"),"reason":format!("release failed: {error}")
                    })), "{event}");
            }
            for epoch in [1, 6] {
                assert_eq!(
                    fs::read_to_string(at(&format!("held-{epoch}")))
                        .unwrap()
                        .trim(),
                    epoch.to_string()
                );
            }
            assert!(Instant::now() >= super::super::deadline::deadlines().unwrap().hard);
            assert_eq!(
                launch.adapter.release("plangraph:AAA-6", 6).unwrap_err(),
                "tick_deadline"
            );
            assert_eq!(
                launch
                    .adapter
                    .start_with_ownership(&json!({}), "rules", &BTreeMap::new())
                    .unwrap_err(),
                ("tick_deadline".into(), false)
            );
            assert_eq!(fs::read_to_string(at("calls")).unwrap(), calls);
        } else if scenario == "claim" {
            let releases = fs::read_to_string(at("released")).unwrap();
            assert!(recorded_seed_release(&releases), "{releases:?}");
        } else {
            assert!(!at("released").exists());
        }
    }
}
