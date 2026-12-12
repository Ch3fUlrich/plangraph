#[path = "deploy_sequence_landed_tests.rs"]
mod landed;

#[path = "deploy_sequence_authority_tests.rs"]
mod authorization;
#[path = "deploy_sequence_host_tests.rs"]
mod host_tests;
#[path = "deploy_sequence_test_checks.rs"]
mod schema_and_tip;

use super::{
    Backend, Context, Direction, Fault, Host, Mode, Outcome, Request, Schema, Sequence, State, Step,
};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

const REV: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const OTHER: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const FAKE_HOSTS: [&str; 3] = ["controller.invalid", "build.invalid", "workstation.invalid"];
type Call = (&'static str, Step, Host, Direction);

struct Fake {
    calls: Vec<Call>,
    complete: BTreeSet<(Step, Host, Direction)>,
    lost_mutation: Option<Host>,
    failed_mutation: Option<Host>,
    lost_reads: u8,
    keeper_memory_low: bool,
    schema: Schema,
    exact_tip: bool,
    tip_matches_remaining: Option<u8>,
    tip_moves_on_tree: Option<Host>,
}

impl Default for Fake {
    fn default() -> Self {
        Self {
            calls: Vec::new(),
            complete: BTreeSet::new(),
            lost_mutation: None,
            failed_mutation: None,
            lost_reads: 0,
            keeper_memory_low: false,
            exact_tip: true,
            tip_matches_remaining: None,
            tip_moves_on_tree: None,
            schema: Schema {
                applied: 28,
                required: 28,
                constraints_verified: true,
            },
        }
    }
}

impl Fake {
    fn record(&mut self, stage: &'static str, c: Context<'_>) {
        assert_eq!(c.hostname, FAKE_HOSTS[c.host as usize]);
        self.calls.push((stage, c.step, c.host, c.direction));
    }
}

impl Backend for Fake {
    fn invariants(&mut self, c: Context<'_>) -> Result<(), Fault> {
        self.record("invariants", c);
        Ok(())
    }

    fn pre(&mut self, c: Context<'_>) -> Result<(), Fault> {
        self.record("pre", c);
        Ok(())
    }

    fn readback(&mut self, c: Context<'_>) -> Result<bool, Fault> {
        self.record("read", c);
        if self.lost_reads != 0 {
            self.lost_reads -= 1;
            return Err(Fault::Unknown("no response".into()));
        }
        Ok(self.complete.contains(&(c.step, c.host, c.direction)))
    }

    fn mutate(&mut self, c: Context<'_>) -> Result<(), Fault> {
        self.record("mutate", c);
        if self.failed_mutation == Some(c.host) {
            self.failed_mutation = None;
            return Err(Fault::Failed("mutation refused before effect".into()));
        }
        self.complete.insert((c.step, c.host, c.direction));
        if self.lost_mutation == Some(c.host) {
            self.lost_mutation = None;
            return Err(Fault::Unknown("reply dropped after effect".into()));
        }
        Ok(())
    }

    fn prepare_tree(&mut self, c: Context<'_>) -> Result<bool, Fault> {
        self.record("tree", c);
        if self.tip_moves_on_tree == Some(c.host) {
            self.exact_tip = false;
        }
        Ok(true)
    }

    fn exact_tip(&mut self, c: Context<'_>) -> Result<bool, Fault> {
        self.record("tip", c);
        if let Some(remaining) = &mut self.tip_matches_remaining {
            self.exact_tip = *remaining > 0;
            *remaining = remaining.saturating_sub(1);
        }
        Ok(self.exact_tip)
    }

    fn schema(&mut self, c: Context<'_>) -> Result<Schema, Fault> {
        self.record("schema", c);
        Ok(self.schema)
    }

    fn check_keeper_memory(&mut self, c: Context<'_>) -> Result<(), Fault> {
        self.record("memory", c);
        if self.keeper_memory_low {
            return Err(Fault::Refused("keeper memory below fixture floor".into()));
        }
        Ok(())
    }
}

#[test]
fn rollout_contract_partial_apply_and_interrupted_rollback_keep_their_direction() {
    let fixture = Fixture::new();
    let seq = fixture.sequence(REV);
    let mut fake = Fake {
        failed_mutation: Some(Host::BuildHost),
        ..Fake::default()
    };
    let step = Step::HoldTimers;
    assert!(matches!(
        apply(&seq, &mut fake, step),
        Err(Fault::Failed(_))
    ));
    assert_eq!(seq.status().unwrap().state(step), State::Partial);
    fake.calls.clear();
    apply(&seq, &mut fake, step).unwrap();
    let forward: Vec<_> = fake
        .calls
        .iter()
        .filter(|(phase, ..)| *phase == "mutate")
        .map(|(_, _, host, _)| *host)
        .collect();
    assert_eq!(forward, [Host::BuildHost, Host::Workstation]);

    fake.lost_mutation = Some(Host::Controller);
    let error = seq.execute(&mut fake, Request::rollback(step)).unwrap_err();
    assert_eq!(error.exit_code(), 75);
    assert_eq!(seq.status().unwrap().state(step), State::Started);
    fake.calls.clear();
    assert!(matches!(
        seq.execute(&mut fake, Request::resume(step)),
        Err(Fault::Refused(_))
    ));
    assert!(fake.calls.is_empty());
    seq.execute(&mut fake, Request::rollback(step)).unwrap();
    let reversed: Vec<_> = fake
        .calls
        .iter()
        .filter(|(phase, ..)| *phase == "mutate")
        .map(|(_, _, host, _)| *host)
        .collect();
    assert_eq!(reversed, [Host::BuildHost, Host::Workstation]);
    assert_eq!(seq.status().unwrap().state(step), State::Pending);
}

struct Fixture {
    _root: tempfile::TempDir,
    tree: std::path::PathBuf,
    trust: std::path::PathBuf,
    journal: std::path::PathBuf,
    token: std::path::PathBuf,
    other_token: std::path::PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let tree = root.path().join("test-tree");
        let trust = root.path().join("fixture-authority");
        fs::create_dir(&tree).unwrap();
        pg_worker_core::run::record_io::ensure_private_dir(&trust).unwrap();
        let token = trust.join("fixture.json");
        let other_token = trust.join("other-fixture.json");
        Self::write_fixture_token(&token, REV, FAKE_HOSTS, 43);
        Self::write_fixture_token(&other_token, OTHER, FAKE_HOSTS, 43);
        Self {
            _root: root,
            journal: tree.join("journal.json"),
            tree,
            trust,
            token,
            other_token,
        }
    }

    fn write_fixture_token(path: &Path, revision: &str, hosts: [&str; 3], expires: i64) {
        let permit = serde_json::json!({
            "version": 1, "purpose": "fixture", "revision": revision,
            "hosts": hosts, "expires_at_micros": expires,
        });
        crate::atomic::write(path, &serde_json::to_vec(&permit).unwrap()).unwrap();
    }

    fn unadmitted<'a>(&'a self, revision: &'a str) -> Sequence<'a> {
        Sequence::new(&self.journal, revision, || 42).for_hosts(&self.tree, FAKE_HOSTS)
    }

    fn sequence<'a>(&'a self, revision: &'a str) -> Sequence<'a> {
        let token = if revision == REV {
            &self.token
        } else {
            &self.other_token
        };
        let mut sequence = self.unadmitted(revision).with_run_token(token);
        sequence.authority = super::Authority::fixture(&self.trust);
        sequence
    }
}

fn apply(seq: &Sequence<'_>, fake: &mut Fake, step: Step) -> Result<Outcome, Fault> {
    seq.execute(fake, Request::apply(step))
}

fn seed(seq: &Sequence<'_>, fake: &mut Fake, stop_before: Step) {
    for step in Step::ALL {
        if step == stop_before {
            break;
        }
        if step == Step::VerifyMerge {
            fake.complete
                .insert((step, Host::Controller, Direction::Forward));
        }
        apply(seq, fake, step).unwrap();
    }
    fake.calls.clear();
}

#[test]
fn rollout_contract_default_dry_run_takes_no_mutating_action_and_writes_no_journal() {
    let fixture = Fixture::new();
    let seq = fixture.sequence(REV);
    let mut fake = Fake::default();
    let outcome = seq
        .execute(&mut fake, Request::new(Step::HoldTimers))
        .unwrap();
    assert!(matches!(
        outcome,
        Outcome::Preview {
            order_refusal: None
        }
    ));
    assert!(fake
        .calls
        .iter()
        .all(|(phase, ..)| matches!(*phase, "invariants" | "pre")));
    assert!(!fixture.journal.exists());
    assert_eq!(
        seq.status().unwrap().state(Step::HoldTimers),
        State::Pending
    );
}

#[test]
fn rollout_contract_revision_order_and_rollback_guard_hold_under_the_lock() {
    let fixture = Fixture::new();
    let seq = fixture.sequence(REV);
    let mut fake = Fake::default();
    apply(&seq, &mut fake, Step::HoldTimers).unwrap();
    let other = fixture.sequence(OTHER);
    assert_eq!(other.status().unwrap().other_revisions, [REV]);
    assert_eq!(
        other.status().unwrap().state(Step::HoldTimers),
        State::Pending
    );
    assert!(matches!(
        apply(&other, &mut fake, Step::Backups),
        Err(Fault::Refused(_))
    ));

    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(fixture.tree.join("journal.json.plangraph-lock"))
        .unwrap();
    // A parallel test that forks while holding an inherited copy can keep the lock busy briefly.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while lock.try_lock().is_err() {
        assert!(
            std::time::Instant::now() < deadline,
            "fixture lock stayed busy"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    fake.calls.clear();
    assert!(matches!(
        apply(&other, &mut fake, Step::Backups),
        Err(Fault::Locked)
    ));
    assert!(fake.calls.is_empty());
    drop(lock);

    fake.lost_mutation = Some(Host::Controller);
    assert!(matches!(
        apply(&seq, &mut fake, Step::Backups),
        Err(Fault::Unknown(_))
    ));
    assert_eq!(seq.status().unwrap().state(Step::Backups), State::Started);
    assert!(matches!(
        seq.execute(&mut fake, Request::rollback(Step::HoldTimers)),
        Err(Fault::Refused(message)) if message.contains("later")
    ));
    assert!(matches!(
        seq.execute(&mut fake, Request::rollback(Step::VerifyMerge)),
        Err(Fault::Refused(message)) if message.contains("pending")
    ));
}

#[test]
fn rollout_contract_resume_observes_each_host_and_does_not_repeat_unknown_mutations() {
    let fixture = Fixture::new();
    let seq = fixture.sequence(REV);
    let step = Step::HoldTimers;
    let mut fake = Fake {
        lost_mutation: Some(Host::BuildHost),
        ..Fake::default()
    };
    assert!(matches!(
        apply(&seq, &mut fake, step),
        Err(Fault::Unknown(_))
    ));
    assert_eq!(seq.status().unwrap().state(step), State::Started);
    assert!(matches!(
        apply(&seq, &mut fake, step),
        Err(Fault::Refused(_))
    ));

    fake.calls.clear();
    fake.lost_reads = 2;
    assert!(matches!(
        seq.execute(&mut fake, Request::resume(step)),
        Err(Fault::Unknown(_))
    ));
    assert_eq!(
        fake.calls
            .iter()
            .filter(|(phase, ..)| *phase == "read")
            .count(),
        2
    );
    assert!(!fake.calls.iter().any(|(phase, ..)| *phase == "mutate"));
    assert_eq!(seq.status().unwrap().state(step), State::Started);

    fake.calls.clear();
    seq.execute(&mut fake, Request::resume(step)).unwrap();
    let actions: Vec<_> = fake
        .calls
        .iter()
        .filter(|(phase, ..)| *phase != "invariants")
        .copied()
        .collect();
    assert_eq!(
        actions
            .iter()
            .filter(|(phase, ..)| *phase == "mutate")
            .map(|(_, _, host, _)| *host)
            .collect::<Vec<_>>(),
        [Host::Workstation],
    );
    assert_eq!(
        &actions[..3]
            .iter()
            .map(|(phase, ..)| *phase)
            .collect::<Vec<_>>(),
        &["read", "read", "read"]
    );
    assert_eq!(seq.status().unwrap().state(step), State::Done);
    assert!(matches!(
        apply(&seq, &mut fake, step),
        Err(Fault::Refused(_))
    ));
}

#[test]
fn rollout_contract_order_preview_reports_refusal_without_applying() {
    let fixture = Fixture::new();
    let seq = fixture.sequence(REV);
    let mut fake = Fake::default();
    let mut request = Request::new(Step::ReleaseTimers);
    let outcome = seq.execute(&mut fake, request).unwrap();
    assert!(matches!(
        outcome,
        Outcome::Preview {
            order_refusal: Some(_)
        }
    ));
    fake.calls.clear();
    request.mode = Mode::CheckOrder;
    assert!(matches!(
        seq.execute(&mut fake, request),
        Err(Fault::Refused(_))
    ));
    assert!(fake.calls.is_empty());
}
