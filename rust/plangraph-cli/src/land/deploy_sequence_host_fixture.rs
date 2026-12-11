use super::*;
use sha2::{Digest, Sha256};

pub(super) const OLD: &[u8] = b"fixture=previous\n";
pub(super) const NEW: &[u8] = b"fixture=checked\n";
pub(super) const JOBS: [[bool; 2]; 3] = [[true, false], [false, true], [false, false]];

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub(super) struct HostReceipt {
    pub(super) hostname: String,
    pub(super) revision: String,
    step: Step,
    direction: Direction,
}

impl HostReceipt {
    fn from_context(c: Context<'_>) -> Self {
        Self {
            hostname: c.hostname.into(),
            revision: c.revision.into(),
            step: c.step,
            direction: c.direction,
        }
    }

    fn verify(&self, c: Context<'_>) -> Result<(), Fault> {
        if self == &Self::from_context(c) {
            return Ok(());
        }
        Err(refuse(c, format!("unexpected receipt {self:?}")))
    }
}

#[derive(Clone)]
pub(super) struct Backup {
    pub(super) bytes: Vec<u8>,
    digest: [u8; 32],
    size: usize,
    revision: String,
}

impl Backup {
    fn stage(c: Context<'_>, source: &[u8], temporary: Vec<u8>) -> Result<Self, Fault> {
        if temporary != source || temporary.is_empty() {
            return Err(refuse(c, "backup copy failed byte or size verification"));
        }
        Ok(Self {
            digest: Sha256::digest(&temporary).into(),
            size: temporary.len(),
            bytes: temporary,
            revision: c.train_revision.into(),
        })
    }

    fn verify(&self, c: Context<'_>) -> Result<(), Fault> {
        if self.revision != c.train_revision
            || self.bytes.len() != self.size
            || self.digest != <[u8; 32]>::from(Sha256::digest(&self.bytes))
        {
            return Err(refuse(c, "backup no longer matches its receipt"));
        }
        Ok(())
    }
}

pub(super) struct FakeHost {
    pub(super) jobs: [bool; 2],
    pub(super) baseline: Option<(String, [bool; 2])>,
    pub(super) backup: Option<Backup>,
    pub(super) config: Vec<u8>,
    pub(super) install_job: Option<HostReceipt>,
    pub(super) installed: Option<HostReceipt>,
    pub(super) tree: String,
    pub(super) release: Option<HostReceipt>,
}

pub(super) struct Fleet<'a> {
    pub(super) hosts: [FakeHost; 3],
    pub(super) effects: Vec<HostReceipt>,
    pub(super) upstream: &'static str,
    pub(super) repository_error: Option<&'static str>,
    pub(super) damaged_copy: bool,
    pub(super) wrong_config_line: bool,
    pub(super) binary_valid: bool,
    pub(super) disconnect_on_install: bool,
    pub(super) attaches: usize,
    pub(super) db_backup: Option<(usize, i64)>,
    pub(super) migration_active: bool,
    pub(super) invariant_ok: bool,
    pub(super) fast_forward: bool,
    pub(super) applied: u32,
    pub(super) constraints: bool,
    pub(super) memory_mb: u64,
    pub(super) memory_after_tree: Option<u64>,
    pub(super) claimed_key: Option<&'static str>,
    pub(super) release_drop: bool,
    pub(super) restart: Option<HostReceipt>,
    pub(super) tip_drifts_after: Option<Host>,
    pub(super) probe_receipts: Vec<HostReceipt>,
    journal: &'a Path,
}

impl<'a> Fleet<'a> {
    pub(super) fn new(fixture: &'a Fixture) -> Self {
        Self {
            hosts: JOBS.map(|jobs| FakeHost {
                jobs,
                baseline: None,
                backup: None,
                config: OLD.into(),
                install_job: None,
                installed: None,
                tree: OTHER.into(),
                release: None,
            }),
            effects: Vec::new(),
            upstream: REV,
            repository_error: None,
            damaged_copy: false,
            wrong_config_line: false,
            binary_valid: true,
            disconnect_on_install: false,
            attaches: 0,
            db_backup: Some((64, 43)),
            migration_active: false,
            invariant_ok: true,
            fast_forward: true,
            applied: 27,
            constraints: false,
            memory_mb: 2048,
            memory_after_tree: None,
            claimed_key: Some("running"),
            release_drop: false,
            restart: None,
            tip_drifts_after: None,
            probe_receipts: Vec::new(),
            journal: &fixture.journal,
        }
    }

    fn host(&self, c: Context<'_>) -> &FakeHost {
        assert_eq!(c.hostname, FAKE_HOSTS[c.host as usize]);
        &self.hosts[c.host as usize]
    }

    fn baseline(&self, c: Context<'_>) -> Result<[bool; 2], Fault> {
        match &self.host(c).baseline {
            Some((revision, jobs)) if revision == c.train_revision => Ok(*jobs),
            _ => Err(refuse(c, "scheduled-job baseline absent for this revision")),
        }
    }

    fn record_effect(&mut self, c: Context<'_>) {
        let journal = super::super::super::journal::Journal::load(self.journal).unwrap();
        let entry = journal.last(c.train_revision, c.step).unwrap();
        assert_eq!(
            (entry.state, entry.direction),
            (State::Started, c.direction)
        );
        assert_eq!(entry.revision, c.train_revision);
        self.effects.push(HostReceipt::from_context(c));
    }
}

fn refuse(c: Context<'_>, reason: impl std::fmt::Display) -> Fault {
    Fault::Refused(format!("{} {}: {reason}", c.hostname, c.revision))
}

fn install(step: Step) -> bool {
    matches!(
        step,
        Step::InstallController | Step::InstallBuildHost | Step::InstallWorkstation
    )
}

impl Backend for Fleet<'_> {
    fn invariants(&mut self, c: Context<'_>) -> Result<(), Fault> {
        if !self.invariant_ok {
            return Err(refuse(c, "unchanged invariant disagrees"));
        }
        Ok(())
    }

    fn pre(&mut self, c: Context<'_>) -> Result<(), Fault> {
        let host = self.host(c);
        match c.step {
            Step::HoldTimers if c.direction == Direction::Rollback => {
                self.baseline(c)?;
            }
            Step::ReleaseTimers => {
                self.baseline(c)?;
            }
            Step::VerifyMerge => {
                if let Some(reason) = self.repository_error {
                    return Err(refuse(c, reason));
                }
            }
            Step::FixHostSync => host
                .backup
                .as_ref()
                .ok_or_else(|| refuse(c, "backup absent"))?
                .verify(c)?,
            step if install(step) && host.install_job.is_some() => {
                return Err(refuse(c, "verified install job is still active"));
            }
            step if install(step) && !self.binary_valid => {
                return Err(refuse(c, "binary proof disagrees with the fixture release"));
            }
            Step::MigrateSchema
                if self.migration_active
                    || !self
                        .db_backup
                        .is_some_and(|(size, at)| (32..=128).contains(&size) && at > c.since) =>
            {
                return Err(refuse(
                    c,
                    "migration activity or database backup precondition failed",
                ));
            }
            _ => {}
        }
        Ok(())
    }

    fn readback(&mut self, c: Context<'_>) -> Result<bool, Fault> {
        let host = self.host(c);
        match c.step {
            Step::HoldTimers | Step::ReleaseTimers => {
                let initial = self.baseline(c)?;
                let hold = (c.step == Step::HoldTimers) == (c.direction == Direction::Forward);
                Ok(host.jobs == if hold { [false; 2] } else { initial })
            }
            Step::Backups => match &host.backup {
                Some(backup) => backup.verify(c).map(|()| true),
                None => Ok(false),
            },
            Step::VerifyMerge => Ok(self.repository_error.is_none()),
            Step::FixHostSync => {
                let expected = if c.direction == Direction::Forward {
                    NEW
                } else {
                    OLD
                };
                Ok(host.config == expected)
            }
            step if install(step) => {
                if let Some(job) = &host.install_job {
                    job.verify(c)?;
                    let reason = format!("verified job still active: {job:?}");
                    self.attaches += 1;
                    return Err(Fault::Unknown(reason));
                }
                host.installed
                    .as_ref()
                    .map_or(Ok(false), |installed| installed.verify(c).map(|()| true))
            }
            Step::MigrateSchema => self.invariants(c).map(|()| true),
            Step::TreeAndKeeper => {
                let Some(receipt) = &self.restart else {
                    return Ok(false);
                };
                if receipt.direction != c.direction {
                    return Ok(false);
                }
                receipt.verify(c)?;
                self.probe_receipts.push(receipt.clone());
                match self.claimed_key {
                    Some("running" | "done") => Ok(true),
                    _ => Err(refuse(
                        c,
                        "claimed fixture key vanished before the service probe",
                    )),
                }
            }
            Step::SyncOtherHosts | Step::HostSyncController => host
                .release
                .as_ref()
                .map_or(Ok(false), |release| release.verify(c).map(|()| true)),
            _ => unreachable!("install steps handled above"),
        }
    }

    fn mutate(&mut self, c: Context<'_>) -> Result<(), Fault> {
        self.record_effect(c);
        let host = &mut self.hosts[c.host as usize];
        match c.step {
            Step::HoldTimers if c.direction == Direction::Forward => {
                host.baseline
                    .get_or_insert_with(|| (c.train_revision.into(), host.jobs));
                host.jobs = [false; 2];
            }
            Step::HoldTimers | Step::ReleaseTimers => {
                let initial = &host.baseline.as_ref().unwrap().1;
                host.jobs = if c.direction == Direction::Rollback && c.step == Step::ReleaseTimers {
                    [false; 2]
                } else {
                    *initial
                };
            }
            Step::Backups => {
                let mut temporary = host.config.clone();
                if self.damaged_copy {
                    temporary[0] ^= 1;
                }
                // Assigning the verified temporary copy models the atomic rename on this host.
                host.backup = Some(Backup::stage(c, &host.config, temporary)?);
            }
            Step::FixHostSync => {
                host.config = if c.direction == Direction::Rollback {
                    host.backup.as_ref().unwrap().bytes.clone()
                } else if self.wrong_config_line {
                    b"fixture=unrelated\n".into()
                } else {
                    NEW.into()
                };
            }
            step if install(step) => {
                let receipt = HostReceipt::from_context(c);
                if self.disconnect_on_install {
                    host.install_job = Some(receipt);
                    return Err(Fault::Unknown("fixture lost the install reply".into()));
                }
                host.installed = Some(receipt);
            }
            Step::MigrateSchema => {
                self.applied = 28;
                self.constraints = true;
            }
            Step::TreeAndKeeper => self.restart = Some(HostReceipt::from_context(c)),
            Step::SyncOtherHosts | Step::HostSyncController => {
                host.release = Some(HostReceipt::from_context(c));
                if self.tip_drifts_after == Some(c.host) {
                    self.upstream = OTHER;
                }
                if self.release_drop {
                    return Err(Fault::Unknown("fixture lost the release reply".into()));
                }
            }
            _ => unreachable!("verify never mutates"),
        }
        Ok(())
    }

    fn prepare_tree(&mut self, c: Context<'_>) -> Result<bool, Fault> {
        if !self.fast_forward {
            return Err(refuse(c, "fixture requires a fast-forward"));
        }
        self.record_effect(c);
        self.hosts[c.host as usize].tree = if c.direction == Direction::Forward {
            c.revision.into()
        } else {
            OTHER.into()
        };
        if let Some(memory_mb) = self.memory_after_tree.take() {
            self.memory_mb = memory_mb;
        }
        Ok(true)
    }

    fn exact_tip(&mut self, c: Context<'_>) -> Result<bool, Fault> {
        Ok(self.upstream == c.revision)
    }

    fn schema(&mut self, _: Context<'_>) -> Result<Schema, Fault> {
        Ok(Schema {
            applied: self.applied,
            required: 28,
            constraints_verified: self.constraints,
        })
    }

    fn check_keeper_memory(&mut self, c: Context<'_>) -> Result<(), Fault> {
        if self.memory_mb < 1024 {
            return Err(refuse(
                c,
                format!(
                    "available {} MiB below fixture restart floor",
                    self.memory_mb
                ),
            ));
        }
        Ok(())
    }
}
