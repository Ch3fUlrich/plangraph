#[path = "deploy_sequence_host_fixture.rs"]
mod fixture;

use super::*;
use fixture::{Fleet, HostReceipt, JOBS, NEW, OLD};

fn run(seq: &Sequence<'_>, fleet: &mut Fleet<'_>, step: Step) -> Result<Outcome, Fault> {
    seq.execute(fleet, Request::apply(step))
}

fn advance(seq: &Sequence<'_>, fleet: &mut Fleet<'_>, until: Step) {
    for step in Step::ALL.into_iter().take_while(|step| *step < until) {
        run(seq, fleet, step).unwrap();
    }
}

fn refusal(result: Result<Outcome, Fault>, role: Host, reason: &str) {
    let Err(Fault::Refused(actual)) = result else {
        panic!("expected {reason}, got {result:?}");
    };
    assert!(actual.contains(reason), "{actual}");
    assert!(actual.contains(FAKE_HOSTS[role as usize]), "{actual}");
    assert!(actual.contains(REV), "{actual}");
}

#[test]
fn rollout_contract_host_jobs_restore_only_the_role_baseline() {
    let fixture = Fixture::new();
    let seq = fixture.sequence(REV);
    let mut fleet = Fleet::new(&fixture);
    run(&seq, &mut fleet, Step::HoldTimers).unwrap();
    for (host, initial) in fleet.hosts.iter().zip(JOBS) {
        assert_eq!(host.jobs, [false; 2]);
        assert_eq!(host.baseline, Some((REV.into(), initial)));
    }
    for step in Step::ALL
        .into_iter()
        .skip(1)
        .take_while(|step| *step < Step::ReleaseTimers)
    {
        run(&seq, &mut fleet, step).unwrap();
    }
    let before = fleet.effects.len();
    let build = Host::BuildHost as usize;
    let saved = fleet.hosts[build].baseline.take();
    refusal(
        run(&seq, &mut fleet, Step::ReleaseTimers),
        Host::BuildHost,
        "baseline absent",
    );
    assert_eq!(fleet.effects.len(), before);
    fleet.hosts[build].baseline = Some((OTHER.into(), JOBS[build]));
    refusal(
        run(&seq, &mut fleet, Step::ReleaseTimers),
        Host::BuildHost,
        "baseline absent",
    );
    assert_eq!(fleet.effects.len(), before);

    fleet.hosts[build].baseline = saved;
    run(&seq, &mut fleet, Step::ReleaseTimers).unwrap();
    for (host, initial) in fleet.hosts.iter().zip(JOBS) {
        assert_eq!(host.jobs, initial);
    }
}

#[test]
fn rollout_contract_host_backups_are_verified_before_publish_overwrite_and_restore() {
    let fixture = Fixture::new();
    let seq = fixture.sequence(REV);
    let mut fleet = Fleet::new(&fixture);
    run(&seq, &mut fleet, Step::HoldTimers).unwrap();
    fleet.damaged_copy = true;
    refusal(
        run(&seq, &mut fleet, Step::Backups),
        Host::Controller,
        "backup copy failed",
    );
    assert!(fleet.hosts.iter().all(|host| host.backup.is_none()));

    fleet.damaged_copy = false;
    run(&seq, &mut fleet, Step::Backups).unwrap();
    run(&seq, &mut fleet, Step::VerifyMerge).unwrap();
    let host = Host::BuildHost as usize;
    let saved = fleet.hosts[host].backup.clone();
    fleet.hosts[host].backup.as_mut().unwrap().bytes[0] ^= 1;
    let before = fleet.effects.len();
    refusal(
        run(&seq, &mut fleet, Step::FixHostSync),
        Host::BuildHost,
        "backup no longer matches",
    );
    assert_eq!(fleet.effects.len(), before);
    assert!(fleet.hosts.iter().all(|host| host.config == OLD));

    fleet.hosts[host].backup = saved;
    fleet.wrong_config_line = true;
    assert!(
        matches!(run(&seq, &mut fleet, Step::FixHostSync), Err(Fault::Failed(reason)) if reason.contains("readback"))
    );
    fleet.wrong_config_line = false;
    run(&seq, &mut fleet, Step::FixHostSync).unwrap();
    assert!(fleet.hosts.iter().all(|host| host.config == NEW));
    fleet.hosts[host].backup.as_mut().unwrap().bytes.pop();
    let before = fleet.effects.len();
    refusal(
        seq.execute(&mut fleet, Request::rollback(Step::FixHostSync)),
        Host::BuildHost,
        "backup no longer matches",
    );
    assert_eq!(fleet.effects.len(), before);
}

#[test]
fn rollout_contract_host_merge_preconditions_and_strict_tip_refuse_before_effects() {
    let fixture = Fixture::new();
    let seq = fixture.sequence(REV);
    let mut fleet = Fleet::new(&fixture);
    advance(&seq, &mut fleet, Step::VerifyMerge);
    let before = fleet.effects.len();
    for reason in [
        "wrong branch",
        "dirty checkout",
        "index lock",
        "fetch failed",
        "invalid first-parent ancestry",
    ] {
        fleet.repository_error = Some(reason);
        refusal(
            run(&seq, &mut fleet, Step::VerifyMerge),
            Host::Controller,
            reason,
        );
        assert_eq!(fleet.effects.len(), before);
        assert_eq!(
            seq.status().unwrap().state(Step::VerifyMerge),
            State::Pending
        );
    }
    fleet.repository_error = None;
    fleet.upstream = OTHER;
    refusal(
        run(&seq, &mut fleet, Step::VerifyMerge),
        Host::Controller,
        "trusted upstream tip",
    );
    assert_eq!(fleet.effects.len(), before);
    assert_eq!(
        seq.status().unwrap().state(Step::VerifyMerge),
        State::Pending
    );

    fleet.upstream = REV;
    run(&seq, &mut fleet, Step::VerifyMerge).unwrap();
    assert_eq!(fleet.effects.len(), before);
}

#[test]
fn rollout_contract_host_install_resumes_only_the_verified_job_or_completion() {
    let fixture = Fixture::new();
    let seq = fixture.sequence(REV);
    let mut fleet = Fleet::new(&fixture);
    let step = Step::InstallController;
    advance(&seq, &mut fleet, step);
    let before = fleet.effects.len();
    fleet.binary_valid = false;
    refusal(
        run(&seq, &mut fleet, step),
        Host::Controller,
        "binary proof disagrees",
    );
    assert_eq!(fleet.effects.len(), before);
    fleet.binary_valid = true;
    fleet.disconnect_on_install = true;
    assert!(matches!(
        run(&seq, &mut fleet, step),
        Err(Fault::Unknown(_))
    ));
    assert_eq!(seq.status().unwrap().state(step), State::Started);
    let before = fleet.effects.len();
    assert!(
        matches!(run(&seq, &mut fleet, step), Err(Fault::Refused(reason)) if reason.contains("use resume"))
    );
    refusal(
        seq.execute(&mut fleet, Request::rollback(step)),
        Host::Controller,
        "still active",
    );
    assert!(
        matches!(seq.execute(&mut fleet, Request::resume(step)), Err(Fault::Unknown(reason)) if reason.contains("verified job"))
    );
    assert_eq!(fleet.attaches, 2);
    assert_eq!(fleet.effects.len(), before);

    let exact = fleet.hosts[0].install_job.take().unwrap();
    let mut wrong = exact.clone();
    wrong.revision = OTHER.into();
    fleet.hosts[0].installed = Some(wrong);
    refusal(
        seq.execute(&mut fleet, Request::resume(step)),
        Host::Controller,
        "unexpected receipt",
    );
    fleet.hosts[0].installed = Some(exact.clone());
    seq.execute(&mut fleet, Request::resume(step)).unwrap();
    assert_eq!(fleet.effects.len(), before);
    assert_eq!(seq.status().unwrap().state(step), State::Done);
    eprintln!(
        "FAKE HOST INSTALL RECEIPT {}",
        serde_json::to_string(&exact).unwrap()
    );
    fleet.disconnect_on_install = false;
    for (step, role) in [
        (Step::InstallBuildHost, Host::BuildHost),
        (Step::InstallWorkstation, Host::Workstation),
    ] {
        run(&seq, &mut fleet, step).unwrap();
        assert_eq!(
            fleet.hosts[role as usize]
                .installed
                .as_ref()
                .unwrap()
                .hostname,
            FAKE_HOSTS[role as usize]
        );
    }
}

#[test]
fn rollout_contract_host_schema_preconditions_require_fresh_sane_database_backup() {
    let fixture = Fixture::new();
    let seq = fixture.sequence(REV);
    let mut fleet = Fleet::new(&fixture);
    let step = Step::MigrateSchema;
    advance(&seq, &mut fleet, step);
    let before = fleet.effects.len();
    for invalid in [None, Some((0, 43)), Some((64, 42)), Some((512, 43))] {
        fleet.db_backup = invalid;
        refusal(
            run(&seq, &mut fleet, step),
            Host::Controller,
            "backup precondition",
        );
    }
    fleet.db_backup = Some((64, 43));
    fleet.migration_active = true;
    refusal(
        run(&seq, &mut fleet, step),
        Host::Controller,
        "migration activity",
    );
    fleet.migration_active = false;
    fleet.invariant_ok = false;
    refusal(
        run(&seq, &mut fleet, step),
        Host::Controller,
        "unchanged invariant",
    );
    assert_eq!(fleet.effects.len(), before);
    fleet.invariant_ok = true;
    run(&seq, &mut fleet, step).unwrap();
    assert_eq!(fleet.applied, 28);
    assert!(fleet.constraints);
}

#[test]
fn rollout_contract_host_memory_refusal_precedes_every_keeper_effect() {
    let fixture = Fixture::new();
    let seq = fixture.sequence(REV);
    let mut fleet = Fleet::new(&fixture);
    let step = Step::TreeAndKeeper;
    advance(&seq, &mut fleet, step);
    for (direction, request) in [
        ("forward", Request::apply(step)),
        ("rollback", Request::rollback(step)),
    ] {
        fleet.memory_mb = 128;
        let before = fleet.effects.len();
        let tree = fleet.hosts[0].tree.clone();
        let restart = fleet.restart.clone();
        let result = seq.execute(&mut fleet, request);
        eprintln!(
            "FAKE HOST MEMORY REFUSAL {direction} effects={} {result:?}",
            fleet.effects.len() - before
        );
        refusal(result, Host::Controller, "available 128 MiB");
        assert_eq!(
            fleet.effects.len(),
            before,
            "low memory reached a fake host mutation"
        );
        assert_eq!(fleet.hosts[0].tree, tree);
        assert_eq!(fleet.restart, restart);

        fleet.memory_mb = 2048;
        seq.execute(&mut fleet, request).unwrap();
    }
}

#[test]
fn rollout_contract_host_keeper_probes_after_the_restart_marker_and_accepts_terminal_key() {
    let fixture = Fixture::new();
    let seq = fixture.sequence(REV);
    let mut fleet = Fleet::new(&fixture);
    let step = Step::TreeAndKeeper;
    advance(&seq, &mut fleet, step);
    fleet.fast_forward = false;
    let before = fleet.effects.len();
    refusal(
        run(&seq, &mut fleet, step),
        Host::Controller,
        "fast-forward",
    );
    assert_eq!(fleet.effects.len(), before);
    fleet.fast_forward = true;
    fleet.memory_after_tree = Some(128);
    refusal(
        run(&seq, &mut fleet, step),
        Host::Controller,
        "available 128 MiB",
    );
    assert!(fleet.restart.is_none());
    assert!(fleet.probe_receipts.is_empty());
    fleet.memory_mb = 2048;
    fleet.claimed_key = None;
    refusal(
        run(&seq, &mut fleet, step),
        Host::Controller,
        "claimed fixture key vanished",
    );
    let restart = fleet.restart.clone().unwrap();
    assert_eq!(
        fleet.probe_receipts.as_slice(),
        std::slice::from_ref(&restart)
    );
    fleet.claimed_key = Some("done");
    let before = fleet.effects.len();
    run(&seq, &mut fleet, step).unwrap();
    assert_eq!(fleet.effects.len(), before);
    assert_eq!(fleet.probe_receipts.last(), Some(&restart));
}

#[test]
fn rollout_contract_host_sync_rechecks_tip_before_moving_the_next_role() {
    let fixture = Fixture::new();
    let seq = fixture.sequence(REV);
    let mut fleet = Fleet::new(&fixture);
    let step = Step::SyncOtherHosts;
    advance(&seq, &mut fleet, step);
    fleet.tip_drifts_after = Some(Host::BuildHost);
    let result = run(&seq, &mut fleet, step);
    eprintln!("FAKE HOST SYNC RECEIPT {:?}", fleet.hosts[1].release);
    assert!(matches!(result, Err(Fault::Refused(_))));
    assert_eq!(fleet.hosts[1].tree, REV);
    assert_eq!(
        fleet.hosts[2].tree, OTHER,
        "stale tip moved the workstation"
    );
    assert!(fleet.hosts[2].release.is_none());
}

#[test]
fn rollout_contract_host_sync_resume_requires_exact_receipt_and_records_no_work() {
    let fixture = Fixture::new();
    let seq = fixture.sequence(REV);
    let mut fleet = Fleet::new(&fixture);
    let step = Step::HostSyncController;
    advance(&seq, &mut fleet, step);
    fleet.release_drop = true;
    assert!(matches!(
        run(&seq, &mut fleet, step),
        Err(Fault::Unknown(_))
    ));
    let before = fleet.effects.len();
    let exact: HostReceipt = fleet.hosts[0].release.clone().unwrap();
    let mut wrong = exact.clone();
    wrong.hostname = FAKE_HOSTS[1].into();
    fleet.hosts[0].release = Some(wrong);
    refusal(
        seq.execute(&mut fleet, Request::resume(step)),
        Host::Controller,
        "unexpected receipt",
    );
    let mut wrong = exact.clone();
    wrong.revision = OTHER.into();
    fleet.hosts[0].release = Some(wrong);
    refusal(
        seq.execute(&mut fleet, Request::resume(step)),
        Host::Controller,
        "unexpected receipt",
    );
    fleet.hosts[0].release = Some(exact.clone());
    seq.execute(&mut fleet, Request::resume(step)).unwrap();
    assert_eq!(fleet.effects.len(), before);
    assert_eq!(seq.status().unwrap().state(step), State::Done);
    eprintln!(
        "FAKE HOST RELEASE RECEIPT {}",
        serde_json::to_string(&exact).unwrap()
    );
}
