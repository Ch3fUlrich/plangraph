use super::fleet::*;
use super::ledger::{Ledger, Pins};
use pg_worker_core::hosts::{HostEntry, HostRegistry, Transport};
use serde_json::json;
use std::collections::BTreeMap;

const NOW: i64 = 1_800_000_000;

/// The example registry (`code` over ssh and WSL, `workstation` over ssh) where the Linux
/// `compact` host also holds the plangraph checkout but is reached only through the keeper.
fn registry() -> HostRegistry {
    let mut registry = HostRegistry::from_json_str(include_str!(
        "../../../../docs/schemas/examples/hosts.example.json"
    ))
    .unwrap();
    let checkout = registry.hosts[0].repos.clone();
    let keeper = &mut registry.hosts[2];
    keeper.repos = checkout;
    keeper.transport = Transport::Keeper;
    keeper.ssh_target = None;
    registry.validate().unwrap();
    registry
}

fn pins() -> Pins {
    Pins {
        manifest_sha256: "a".repeat(64),
        release_stamp: "b".repeat(64),
    }
}

fn ledger(host: &str, written_at: i64, key: &str) -> Ledger {
    serde_json::from_value(json!({
        "schema": 1, "host": host, "written_at": written_at, "pins": pins(),
        "rows": [{"key": key, "state": "live", "reason": ""}],
    }))
    .unwrap()
}

fn printed(ledger: &Ledger) -> Result<Answer, String> {
    Ok(Answer {
        code: 0,
        stdout: format!("{}\n", serde_json::to_string(ledger).unwrap()).into_bytes(),
        stderr: Vec::new(),
    })
}

fn answer(code: i32, stdout: &str, stderr: &str) -> Result<Answer, String> {
    Ok(Answer {
        code,
        stdout: stdout.into(),
        stderr: stderr.into(),
    })
}

struct Fake(BTreeMap<String, Result<Answer, String>>);

impl Fake {
    fn new(answers: impl IntoIterator<Item = (&'static str, Result<Answer, String>)>) -> Self {
        Self(
            answers
                .into_iter()
                .map(|(host, answer)| (host.to_owned(), answer))
                .collect(),
        )
    }
}

impl Remote for Fake {
    fn run(&self, host: &HostEntry) -> Result<Answer, String> {
        assert_ne!(host.transport, Transport::Keeper, "a keeper host was asked");
        self.0
            .get(&host.id)
            .cloned()
            .unwrap_or_else(|| Err("no answer".into()))
    }
}

fn outcomes(fake: &Fake) -> BTreeMap<String, Result<Ledger, String>> {
    run_fleet_results(&registry(), "plangraph", &pins(), || NOW, fake)
        .unwrap()
        .into_iter()
        .map(|outcome| (outcome.host, outcome.ledger))
        .collect()
}

fn reason(result: &Result<Ledger, String>) -> &str {
    result.as_ref().expect_err("expected a failed host")
}

#[test]
fn fleet_skips_a_keeper_transport_host_by_the_registry_rules() {
    let registry = registry();
    let ids: Vec<_> = hosts_from_registry(&registry, "plangraph")
        .unwrap()
        .into_iter()
        .map(|host| host.id.as_str())
        .collect();
    assert_eq!(ids, ["code", "workstation"]);
    let fake = Fake::new([
        ("code", printed(&ledger("code", NOW, "unit:a"))),
        (
            "workstation",
            printed(&ledger("workstation", NOW, "unit:a")),
        ),
    ]);
    let results = outcomes(&fake);
    assert_eq!(
        results.keys().map(String::as_str).collect::<Vec<_>>(),
        ["code", "workstation"]
    );
    assert!(hosts_from_registry(&registry, "other").is_err());
}

#[test]
fn fleet_returns_the_other_hosts_when_one_fails() {
    let code = ledger("code", NOW, "unit:a");
    let fake = Fake::new([
        ("code", printed(&code)),
        (
            "workstation",
            answer(1, "", "first line\nmanifest unreadable\n"),
        ),
    ]);
    let results = outcomes(&fake);
    assert_eq!(results["code"].as_ref().unwrap(), &code);
    assert_eq!(
        reason(&results["workstation"]),
        "check exited 1: manifest unreadable"
    );

    let fake = Fake::new([("code", printed(&code))]);
    let results = outcomes(&fake);
    assert_eq!(results["code"].as_ref().unwrap(), &code);
    assert_eq!(reason(&results["workstation"]), "unreachable: no answer");
}

#[test]
fn fleet_treats_unparsable_output_as_a_failure() {
    let code = ledger("code", NOW, "unit:a");
    for stdout in ["", "not a ledger", "{\"schema\":1}", "[]"] {
        let fake = Fake::new([
            ("code", printed(&code)),
            ("workstation", answer(0, stdout, "")),
        ]);
        let results = outcomes(&fake);
        assert!(
            reason(&results["workstation"]).starts_with("unparsable ledger: "),
            "{stdout:?}: {:?}",
            results["workstation"]
        );
        assert_eq!(results["code"].as_ref().unwrap(), &code);
    }
}

#[test]
fn fleet_refuses_other_pins_another_host_a_reported_reason_or_an_old_sample() {
    let mut other_pins = ledger("workstation", NOW, "unit:a");
    other_pins.pins = Some(Pins {
        manifest_sha256: "c".repeat(64),
        release_stamp: "b".repeat(64),
    });
    let mut no_pins = ledger("workstation", NOW, "unit:a");
    no_pins.pins = None;
    let mut sampled_badly = ledger("workstation", NOW, "unit:a");
    sampled_badly.reason = Some("checkout changed".into());
    let mut empty = ledger("workstation", NOW, "unit:a");
    empty.rows.clear();
    let cases = [
        (other_pins, "ledger pins differ from the expected release"),
        (no_pins, "ledger pins differ from the expected release"),
        (
            ledger("code", NOW, "unit:a"),
            "ledger names another host: code",
        ),
        (sampled_badly, "host could not sample: checkout changed"),
        (empty, "incomplete ledger"),
        (
            ledger("workstation", NOW - 3601, "unit:a"),
            "ledger written at 1799996399 is not fresh",
        ),
    ];
    for (printed_ledger, expected) in cases {
        let fake = Fake::new([
            ("code", printed(&ledger("code", NOW, "unit:a"))),
            ("workstation", printed(&printed_ledger)),
        ]);
        assert_eq!(reason(&outcomes(&fake)["workstation"]), expected);
    }
    // An alias of the host is the same host.
    let fake = Fake::new([
        ("code", printed(&ledger("devbox", NOW, "unit:a"))),
        ("workstation", printed(&ledger("winbox", NOW, "unit:a"))),
    ]);
    assert!(outcomes(&fake).values().all(Result::is_ok));
}

#[test]
fn fleet_results_carry_the_ledger_of_this_call_and_cache_only_accepted_ones() {
    let cache = tempfile::tempdir().unwrap();
    let first = [
        ledger("code", NOW - 60, "unit:a"),
        ledger("workstation", NOW - 60, "unit:a"),
    ];
    let fake = Fake::new([
        ("code", printed(&first[0])),
        ("workstation", printed(&first[1])),
    ]);
    let results = run_fleet_results(&registry(), "plangraph", &pins(), || NOW, &fake).unwrap();
    assert!(cache_ledgers(cache.path(), &results).is_empty());

    let second = ledger("code", NOW, "unit:b");
    let fake = Fake::new([
        ("code", printed(&second)),
        ("workstation", answer(0, "garbage", "")),
    ]);
    let results = run_fleet_results(&registry(), "plangraph", &pins(), || NOW, &fake).unwrap();
    assert_eq!(results[0].ledger.as_ref().unwrap(), &second);
    // The cached workstation ledger is fresh and pinned, yet the answer of this call decides.
    assert!(results[1].ledger.is_err());
    assert!(cache_ledgers(cache.path(), &results).is_empty());
    let cached = |host: &str| -> Ledger {
        serde_json::from_slice(&std::fs::read(cache.path().join(format!("{host}.json"))).unwrap())
            .unwrap()
    };
    assert_eq!(cached("code"), second);
    assert_eq!(cached("workstation"), first[1]);
}

#[test]
fn fleet_processes_run_locally_or_over_ssh_through_wsl() {
    let mut registry = registry();
    let words = |host: &HostEntry| {
        let command = Processes::command(host).unwrap();
        std::iter::once(command.get_program())
            .chain(command.get_args())
            .map(|word| word.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
    };
    let wsl = words(&registry.hosts[0]);
    assert_eq!(wsl[0], "ssh");
    assert!(
        wsl.contains(&"linux-worker.example.invalid".to_owned()),
        "{wsl:?}"
    );
    let tail = wsl.iter().position(|word| word == "wsl.exe").unwrap();
    assert_eq!(
        &wsl[tail..tail + 4],
        ["wsl.exe", "--distribution", "Ubuntu", "--exec"]
    );
    assert_eq!(&wsl[wsl.len() - 3..], CHECK_ARGV);
    let plain = words(&registry.hosts[1]);
    assert_eq!(plain[0], "ssh");
    assert!(!plain.contains(&"wsl.exe".to_owned()));
    assert_eq!(&plain[plain.len() - 3..], CHECK_ARGV);
    let local = &mut registry.hosts[1];
    local.transport = Transport::Local;
    assert_eq!(words(local), CHECK_ARGV);
}
