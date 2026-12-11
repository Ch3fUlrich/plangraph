use super::clock::timestamp;
use super::config::valid_id;
use super::finding::{Ack, Finding, Severity, Signal, State};
use crate::atomic;
use serde::de::DeserializeOwned;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

pub(super) const FLOOD_LIMIT: usize = 20;
const REOPEN_SECONDS: i64 = 7 * 86_400;
const UNACKED_SECONDS: i64 = 86_400;

#[derive(Default)]
pub(super) struct Inbox {
    findings: BTreeMap<String, Finding>,
    new_findings: usize,
}

#[derive(Default)]
pub(super) struct Changes {
    pub urgent: Vec<Finding>,
    pub dropped: usize,
}

pub(super) struct Reading<'a> {
    pub host: &'a str,
    pub check: &'a str,
    pub probe: Option<&'a str>,
    pub dedup: &'a str,
    pub to: &'a [String],
    pub now: i64,
    pub period: i64,
    pub clear_after: u32,
}

impl Reading<'_> {
    fn key(&self, subject: &str) -> String {
        // A reasonless event keeps the existing key without a trailing separator.
        let template = if subject.is_empty() {
            self.dedup
                .strip_suffix(":<normalized reason>")
                .unwrap_or(self.dedup)
        } else {
            self.dedup
        };
        template
            .replace("<host>", self.host)
            .replace("<check>", self.probe.unwrap_or(self.check))
            .replace("<normalized reason>", subject)
    }

    fn applies_to(&self, finding: &Finding) -> bool {
        finding.host == self.host
            && finding.check == self.check
            && finding.probe.as_deref() == self.probe
    }
}

impl Inbox {
    pub fn observe(&mut self, reading: &Reading<'_>, signals: Vec<Signal>) -> Changes {
        self.observe_with_coverage(reading, signals, true)
    }

    /// Publish proven signals while leaving absent signals untouched on incomplete reads.
    pub fn observe_with_coverage(
        &mut self,
        reading: &Reading<'_>,
        signals: Vec<Signal>,
        complete: bool,
    ) -> Changes {
        let mut changes = Changes::default();
        let mut active = BTreeSet::new();
        for signal in signals {
            let key = reading.key(&signal.subject);
            if active.insert(key.clone()) {
                self.fire(reading, key, signal, &mut changes);
            }
        }
        if !complete {
            return changes;
        }
        let now = timestamp(reading.now);
        for finding in self.findings.values_mut() {
            if finding.is_open() && reading.applies_to(finding) && !active.contains(&finding.key) {
                finding.passes = finding.passes.saturating_add(1);
                if finding.passes >= reading.clear_after {
                    finding.cleared_at = Some(now);
                    finding.state = State::Cleared;
                }
                finding.touch();
            }
        }
        changes
    }

    fn fire(&mut self, reading: &Reading<'_>, key: String, signal: Signal, changes: &mut Changes) {
        let now = timestamp(reading.now);
        let matching = self
            .findings
            .values_mut()
            .filter(|f| f.key == key && reading.applies_to(f))
            .max_by_key(|f| (f.is_open(), f.last_seen));
        let reusable = matching.filter(|f| {
            f.is_open()
                || f.cleared_at.is_some_and(|at| {
                    let age = reading.now.saturating_sub(at.timestamp());
                    (0..=REOPEN_SECONDS).contains(&age)
                })
        });
        if let Some(finding) = reusable {
            let previous = finding.severity;
            let reopened = !finding.is_open();
            if reopened {
                if self.new_findings >= FLOOD_LIMIT {
                    changes.dropped += 1;
                    return;
                }
                self.new_findings += 1;
                finding.reopened = finding.reopened.saturating_add(1);
                finding.cleared_at = None;
                finding.ack = None;
                finding.state = State::Open;
                finding.opened_at = reading.now;
                finding.age_escalated = false;
                finding.severity = previous.raise();
            }
            finding.last_seen = now;
            finding.count = signal
                .window_count
                .unwrap_or_else(|| finding.count.saturating_add(1));
            finding.passes = 0;
            finding.summary = signal.summary;
            finding.evidence = signal.evidence;
            finding.severity = finding.severity.max(signal.severity);
            if finding.ack.is_none()
                && !finding.age_escalated
                && reading.period > 0
                && reading.now.saturating_sub(finding.opened_at)
                    >= reading.period.saturating_mul(36)
            {
                finding.age_escalated = true;
                finding.severity = finding.severity.raise();
            }
            finding.touch();
            if finding.severity == Severity::Urgent && (reopened || previous != Severity::Urgent) {
                changes.urgent.push(finding.clone());
            }
            return;
        }
        if self.new_findings >= FLOOD_LIMIT && reading.check != "oversight.flood" {
            changes.dropped += 1;
            return;
        }
        self.new_findings += 1;
        let mut finding = Finding::new(
            reading.check,
            key,
            reading.host,
            reading.to,
            reading.now,
            signal,
        );
        finding.probe = reading.probe.map(str::to_owned);
        if finding.severity == Severity::Urgent {
            changes.urgent.push(finding.clone());
        }
        self.findings.insert(finding.id.clone(), finding);
    }

    pub fn list(&self, role: &str, now: i64) -> Vec<&Finding> {
        let mut findings: Vec<_> = self
            .findings
            .values()
            .filter(|f| {
                f.to.iter().any(|target| target == role)
                    && (f.is_open() || f.ack.as_ref().is_none_or(|ack| ack.fix_commit.is_none()))
            })
            .collect();
        findings.sort_by_key(|f| {
            let priority = match (f.cleared_at, f.ack.as_ref(), f.reopened) {
                (Some(at), None, _) if now.saturating_sub(at.timestamp()) >= UNACKED_SECONDS => 0,
                (None, _, 1..) => 1,
                (None, _, 0) => 2,
                _ => 3,
            };
            (
                priority,
                std::cmp::Reverse(f.severity),
                f.first_seen,
                f.id.as_str(),
            )
        });
        findings
    }

    pub fn ack(
        &mut self,
        id: &str,
        role: &str,
        now: i64,
        item: Option<&str>,
        lesson: Option<&str>,
        fix: Option<&str>,
    ) -> Result<(), String> {
        let finding = self.findings.get_mut(id).ok_or("finding not found")?;
        if !finding.to.iter().any(|target| target == role) {
            return Err("finding is addressed to another role".into());
        }
        if fix.is_some() && finding.is_open() {
            return Err("the check must clear before recording its fix".into());
        }
        if let Some(fix) = fix {
            if fix.len() != 40 || !fix.bytes().all(|c| c.is_ascii_hexdigit()) {
                return Err("fix needs a 40-character commit sha".into());
            }
        }
        let prior = finding.ack.as_ref();
        finding.ack = Some(Ack {
            by: role.into(),
            at: timestamp(now),
            item: item
                .or_else(|| prior.map(|ack| ack.item.as_str()))
                .filter(|item| !item.trim().is_empty())
                .ok_or("ack needs --item")?
                .into(),
            lesson: lesson
                .map(str::to_owned)
                .or_else(|| prior.and_then(|ack| ack.lesson.clone())),
            fix_commit: fix
                .map(str::to_owned)
                .or_else(|| prior.and_then(|ack| ack.fix_commit.clone())),
        });
        finding.touch();
        Ok(())
    }
}

pub(super) struct Store {
    pub root: PathBuf,
}

impl Store {
    pub fn new(root: &Path) -> Self {
        Self { root: root.into() }
    }

    pub fn read(&self) -> Result<Inbox, String> {
        let mut inbox = Inbox::default();
        for role in entries(&self.root.join("inbox"), true)? {
            for path in entries(&role.join("open"), false)? {
                load_finding(&path, &mut inbox)?;
            }
            for month in entries(&role.join("cleared"), true)? {
                for path in entries(&month, false)? {
                    load_finding(&path, &mut inbox)?;
                }
            }
        }
        Ok(inbox)
    }

    pub fn edit<T>(&self, edit: impl FnOnce(&mut Inbox) -> Result<T, String>) -> Result<T, String> {
        private_dirs(&self.root)?;
        let _lock = atomic::lock(&self.root.join("inbox")).map_err(|e| e.to_string())?;
        let mut inbox = self.read()?;
        let before = inbox.findings.clone();
        let result = edit(&mut inbox)?;
        for (id, finding) in &inbox.findings {
            let prior = before.get(id);
            if prior == Some(finding) {
                continue;
            }
            for role in &finding.to {
                let path = self.finding_path(role, finding)?;
                write_json(&path, finding)?;
                if let Some(prior) = prior {
                    let old_path = self.finding_path(role, prior)?;
                    if old_path != path {
                        match fs::remove_file(old_path) {
                            Ok(()) => (),
                            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                            Err(error) => return Err(error.to_string()),
                        }
                    }
                }
            }
        }
        Ok(result)
    }

    fn finding_path(&self, role: &str, finding: &Finding) -> Result<PathBuf, String> {
        if !valid_id(role) || !valid_id(&finding.id) {
            return Err("invalid inbox role or finding identifier".into());
        }
        let root = self.root.join("inbox").join(role);
        let dir = match finding.cleared_at {
            Some(at) => root.join("cleared").join(at.format("%Y-%m").to_string()),
            None => root.join("open"),
        };
        Ok(dir.join(format!("{}.json", finding.id)))
    }
}

fn load_finding(path: &Path, inbox: &mut Inbox) -> Result<(), String> {
    if path.extension().is_none_or(|ext| ext != "json") {
        return Ok(());
    }
    let Some(finding): Option<Finding> = read_json(path)? else {
        return Ok(());
    };
    if finding.schema != 1
        || path
            .file_stem()
            .is_none_or(|name| name != finding.id.as_str())
    {
        return Err("invalid finding schema or filename".into());
    }
    if inbox
        .findings
        .get(&finding.id)
        .is_none_or(|old| finding.revision > old.revision)
    {
        inbox.findings.insert(finding.id.clone(), finding);
    }
    Ok(())
}

pub(super) fn entries(dir: &Path, folders: bool) -> Result<Vec<PathBuf>, String> {
    let dir = match fs::read_dir(dir) {
        Ok(dir) => dir,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
        Err(error) => return Err(error.to_string()),
    };
    let mut paths = Vec::new();
    for entry in dir {
        let entry = entry.map_err(|e| e.to_string())?;
        let kind = entry.file_type().map_err(|e| e.to_string())?;
        if (folders && kind.is_dir()) || (!folders && kind.is_file()) {
            paths.push(entry.path());
        }
    }
    Ok(paths)
}

pub(super) fn private_dirs(path: &Path) -> Result<(), String> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path).map_err(|e| e.to_string())
}

pub(super) fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, String> {
    atomic::regular(path).map_err(|e| e.to_string())?;
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|e| e.to_string()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

pub(super) fn write_json(path: &Path, value: &impl Serialize) -> Result<(), String> {
    private_dirs(path.parent().ok_or("state file has no parent")?)?;
    let data = serde_json::to_vec(value).map_err(|e| e.to_string())?;
    atomic::write(path, &data).map_err(|e| e.to_string())
}
