//! Shared host-independent safety boundary. No local fallback or network implementation.
use crate::{validate, Capabilities, Envelope, Refusal, Validated};
#[path = "ledger.rs"]
mod ledger;
#[cfg(any(test, feature = "mock"))]
#[path = "mock_transport.rs"]
mod mock_transport;
#[path = "readback.rs"]
mod readback;
#[path = "supersede.rs"]
mod supersede;
pub use ledger::Blocked;
use ledger::{BLOCKED_LIMIT, INVALID_SCOPE};
#[cfg(any(test, feature = "mock"))]
pub use mock_transport::MockTransport;
use readback::matching;
pub use supersede::revision_slug;
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Refused(Refusal),
    Outage,
    /// Terminal refusal: this transport does not support publication; do not retry.
    Unavailable,
    Conflict,
    Unknown,
    /// Verification failed after a possible upstream commit; this is not a rollback.
    Unverified,
    /// Record committed; follow-up failed. Never retry this publication.
    PartialPublication {
        commit: String,
        cause: Box<Error>,
    },
    WritesDisabled,
    InvalidScope,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Receipt(pub String);
#[derive(Clone, Debug)]
pub struct Saved {
    pub envelope: Envelope,
    pub receipt: Receipt,
    pub superseded: bool,
}
pub struct Snapshot {
    pub graph_commit: String,
    pub facts: Vec<Saved>,
}
/// Implementations must atomically upsert nodes AND edges, preserving provenance,
/// scoped by (project, kind, slug). A 412 is Conflict and has no effect.
/// Unknown means the request may have committed; never automatically replay it.
pub trait Transport {
    fn read(&mut self, project: &str) -> Result<Snapshot, Error>;
    fn commit(&mut self, fact: &Validated, if_graph_commit: &str) -> Result<Receipt, Error>;
    /// Flag one saved fact superseded, keeping its record and receipt. Same
    /// precondition and Unknown rules as `commit`; a transport without it refuses.
    fn mark_superseded(&mut self, fact: &Saved, if_graph_commit: &str) -> Result<(), Error> {
        let _ = (fact, if_graph_commit);
        Err(Error::Unavailable)
    }
}
/// `saved` holds only current facts; `superseded` holds earlier versions for history.
pub struct Recall<'a> {
    pub saved: Vec<Envelope>,
    pub superseded: Vec<Envelope>,
    pub graph_commit: String,
    pub retained_blocked: Vec<&'a Blocked>,
    pub stale: bool,
}
pub struct Memory<T> {
    pub transport: T,
    pub writes_enabled: bool,
    blocked: Vec<Blocked>,
}

impl<T: Transport> Memory<T> {
    pub fn new(transport: T) -> Self {
        Self {
            transport,
            writes_enabled: true,
            blocked: vec![],
        }
    }

    pub fn recall(&mut self, project: &str) -> Result<Recall<'_>, Error> {
        if !crate::slug_ok(project) || project.starts_with("routing-") {
            return Err(Error::InvalidScope);
        }
        let snapshot = self.transport.read(project)?;
        let (superseded, saved): (Vec<_>, Vec<_>) = snapshot
            .facts
            .into_iter()
            .filter(|f| f.envelope.project == project)
            .partition(|f| f.superseded);
        Ok(Recall {
            saved: saved.into_iter().map(|f| f.envelope).collect(),
            superseded: superseded.into_iter().map(|f| f.envelope).collect(),
            graph_commit: snapshot.graph_commit,
            retained_blocked: self
                .blocked
                .iter()
                .filter(|b| b.project == project)
                .collect(),
            stale: false,
        })
    }

    pub fn remember(
        &mut self,
        project: &str,
        e: &Envelope,
        caps: &Capabilities,
    ) -> Result<Receipt, Error> {
        let result = self.save(project, e, caps);
        if let Err(ref reason) = result {
            // Retain only sanitized reasons, never caller payloads or receipts.
            if self.blocked.len() == BLOCKED_LIMIT {
                self.blocked.remove(0);
            }
            self.blocked.push(Blocked {
                project: if crate::slug_ok(&e.project) && !e.project.starts_with("routing-") {
                    e.project.clone()
                } else {
                    INVALID_SCOPE.to_owned()
                },
                reason: ledger::reason(reason),
            });
        }
        result
    }

    fn save(&mut self, project: &str, e: &Envelope, caps: &Capabilities) -> Result<Receipt, Error> {
        if !crate::slug_ok(project) || project.starts_with("routing-") || e.project != project {
            return Err(Error::InvalidScope);
        }
        if !self.writes_enabled {
            return Err(Error::WritesDisabled);
        }
        let validated = validate(e, caps).map_err(Error::Refused)?;
        self.publish(e, &validated, caps, true)
    }

    /// Conditional write with read-back. With `supersede`, a current fact with the
    /// same project and slug but other content is archived first (supersede.rs).
    fn publish(
        &mut self,
        e: &Envelope,
        validated: &Validated,
        caps: &Capabilities,
        supersede: bool,
    ) -> Result<Receipt, Error> {
        let mut archived = !supersede;
        let mut attempts = 0;
        while attempts < 3 {
            let before = self.transport.read(&e.project)?;
            // Enforce idempotence here, not in the transport: an equal fact (including
            // its edges) skips the entire commit, including after unknown outcomes.
            if let Some(r) = matching(&before, e) {
                return Ok(r);
            }
            if !archived {
                archived = true;
                if let Some(current) = supersede::replaced(&before, e) {
                    self.archive(&current, e, caps)?;
                    continue; // re-read: the archive moved the graph commit
                }
            }
            attempts += 1;
            let receipt = match self.transport.commit(validated, &before.graph_commit) {
                Ok(r) => Some(r),
                Err(Error::Conflict) => continue, // next attempt MUST re-read
                Err(Error::Unknown) => None,
                Err(e) => return Err(e),
            };
            let after = self.transport.read(&e.project)?;
            let verified = matching(&after, e).ok_or(Error::Unverified)?;
            if receipt.as_ref().is_some_and(|r| r != &verified) {
                return Err(Error::Unverified);
            }
            return Ok(verified);
        }
        Err(Error::Conflict)
    }
}

#[cfg(test)]
#[path = "io_tests.rs"]
mod tests;
