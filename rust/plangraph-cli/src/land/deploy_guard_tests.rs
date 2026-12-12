use super::deploy_guard::{run_cli, run_with};
use crate::deploy_manifest::{
    fleet::{self, Answer, Remote},
    ledger::{Ledger, Pins},
    live::Live,
    report,
};
use pg_worker_core::hosts::HostEntry;
use pg_worker_core::hosts::HostRegistry;
use std::collections::BTreeMap;

const NOW: i64 = 1_800_000_000;
const REGISTRY: &str = include_str!("../../../../docs/schemas/examples/hosts.example.json");

struct Answers(BTreeMap<String, Ledger>);

impl Remote for Answers {
    fn run(&self, host: &HostEntry) -> Result<Answer, String> {
        let stdout = self
            .0
            .get(&host.id)
            .map(serde_json::to_vec)
            .transpose()
            .map_err(|error| error.to_string())?
            .unwrap_or_default();
        Ok(Answer {
            code: 0,
            stdout,
            stderr: Vec::new(),
        })
    }
}

fn ledger(host: &str, pins: &Pins) -> Ledger {
    serde_json::from_value(serde_json::json!({
        "schema": 1, "host": host, "written_at": NOW, "pins": pins,
        "rows": [{"key": "unit:example", "state": "live", "reason": ""}],
    }))
    .unwrap()
}

#[test]
fn refresh_judges_its_own_ledgers_before_writing_the_cache() {
    let registry = HostRegistry::from_json_str(REGISTRY).unwrap();
    let pins = Pins {
        manifest_sha256: "a".repeat(64),
        release_stamp: "b".repeat(64),
    };
    let cache = tempfile::tempdir().unwrap();
    let live: BTreeMap<_, _> = fleet::hosts_from_registry(&registry, report::REPO)
        .unwrap()
        .iter()
        .map(|host| (host.id.clone(), ledger(&host.id, &pins)))
        .collect();
    let host = registry.resolve("devbox").unwrap();
    let mut overdue = live.clone();
    let pending = overdue.get_mut(&host.id).unwrap();
    pending.written_at -= 5;
    pending.rows[0].entry.state = Live::Missing;
    pending.rows[0].not_live_since = Some(NOW - 86_401);
    ledger("devbox", &pins)
        .write(&cache.path().join("devbox.json"))
        .unwrap();

    let check = |answers| {
        run_with(
            &registry,
            &pins,
            &[],
            cache.path(),
            &|| NOW,
            &Answers(answers),
        )
    };
    let refused = check(overdue).unwrap_err();
    assert!(
        refused.contains("deploy_not_live: code unit:example"),
        "{refused}"
    );
    let mut missing = live.clone();
    missing.remove(&host.id);
    let refused = check(missing).unwrap_err();
    assert!(refused.contains("deploy_refresh_failed: code"), "{refused}");
    assert!(check(live).unwrap()[0].starts_with("DEPLOY-LIVE "));
}

#[test]
fn cached_guard_uses_the_landing_base_even_from_the_candidate_checkout() {
    use super::build_tests::{g, Fx};
    use std::fs;

    let fx = Fx::new();
    for (path, contents) in [
        ("rust/lib.rs", "// existing release\n"),
        ("deploy/manifest.toml", "version = 1\n"),
    ] {
        let file = fx.path().join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, contents).unwrap();
    }
    g(fx.path(), &["add", "rust", "deploy"]);
    g(fx.path(), &["commit", "-qm", "release inputs"]);
    let base = fx.base();
    let pins = Pins::from_repo(fx.path()).unwrap();
    let candidate = fx.commit(&base, "rust/lib.rs", "// train code\n");
    g(fx.path(), &["checkout", "-q", "--detach", &candidate]);
    assert_ne!(Pins::from_repo(fx.path()).unwrap(), pins);

    let cache = tempfile::tempdir().unwrap();
    let registry_path = cache.path().join("registry.json");
    fs::write(&registry_path, REGISTRY).unwrap();
    let registry = HostRegistry::from_json_str(REGISTRY).unwrap();
    for host in fleet::hosts_from_registry(&registry, report::REPO).unwrap() {
        let mut live = ledger(&host.id, &pins);
        live.written_at = chrono::Utc::now().timestamp();
        live.write(&cache.path().join(format!("{}.json", host.id)))
            .unwrap();
    }
    let flags = BTreeMap::from([
        ("repo".into(), fx.path().display().to_string()),
        ("base".into(), base),
        ("hosts".into(), registry_path.display().to_string()),
        ("deploy-ledgers".into(), cache.path().display().to_string()),
    ]);
    assert!(run_cli(cache.path(), &flags).unwrap()[0].starts_with("DEPLOY-LIVE "));
}
