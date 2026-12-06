//! Supersede: a later fact with the same project and slug replaces the current one,
//! and the earlier version stays readable as a superseded record (history).
//!
//! Same kind: the earlier version is copied to a revision slug and that copy is
//! flagged superseded, then the caller upserts the original identity. Changed kind:
//! the identities differ, so the earlier record itself is flagged superseded.
//! Every step reads back; an interrupted run repeats safely because the copy and
//! the flag are idempotent.
use super::{readback::same, Error, Memory, Saved, Snapshot, Transport};
use crate::{validate, Capabilities, Envelope};

/// Revision slugs stay below 40 characters and carry no digits in their suffix:
/// worker-core redaction treats a 40+ character run of letters and digits as a
/// secret, which would refuse the archive and block the update.
const MAX_SLUG: usize = 39;
const SUFFIX_LETTERS: usize = 8;

/// The current fact `e` replaces: same project and slug, any kind, other content
/// or provenance.
pub(super) fn replaced(snapshot: &Snapshot, e: &Envelope) -> Option<Saved> {
    snapshot
        .facts
        .iter()
        .find(|f| {
            !f.superseded
                && f.envelope.project == e.project
                && f.envelope.slug == e.slug
                && !same(&f.envelope, e)
        })
        .cloned()
}

/// Stable revision slug of one version: `<slug prefix>-rev-<8 letters a-p>` from
/// sha256(kind, content, source hash), at most 39 characters.
pub fn revision_slug(e: &Envelope) -> String {
    let joined = [e.kind.as_str(), &e.content, &e.source.hash].join("\0");
    let hash = crate::memory_file::content_hash(joined.as_bytes());
    let suffix = &hash[..SUFFIX_LETTERS];
    let room = MAX_SLUG - "-rev-".len() - SUFFIX_LETTERS;
    let prefix: String = e.slug.chars().take(room).collect();
    format!("{}-rev-{suffix}", prefix.trim_end_matches('-'))
}

fn find(snapshot: &Snapshot, e: &Envelope) -> Option<Saved> {
    snapshot
        .facts
        .iter()
        .find(|f| same(&f.envelope, e))
        .cloned()
}

impl<T: Transport> Memory<T> {
    /// Keep `current` as history before `next` replaces it.
    pub(super) fn archive(
        &mut self,
        current: &Saved,
        next: &Envelope,
        caps: &Capabilities,
    ) -> Result<(), Error> {
        let target = if current.envelope.kind == next.kind {
            let mut revision = current.envelope.clone();
            revision.slug = revision_slug(&current.envelope);
            let validated = validate(&revision, caps).map_err(Error::Refused)?;
            let snapshot = self.transport.read(&revision.project)?;
            if find(&snapshot, &revision).is_some_and(|f| f.superseded) {
                return Ok(()); // archived by an earlier, interrupted run
            }
            self.publish(&revision, &validated, caps, false)?;
            revision
        } else {
            current.envelope.clone()
        };
        for _ in 0..3 {
            let snapshot = self.transport.read(&target.project)?;
            let fact = find(&snapshot, &target).ok_or(Error::Unverified)?;
            if fact.superseded {
                return Ok(());
            }
            match self
                .transport
                .mark_superseded(&fact, &snapshot.graph_commit)
            {
                Ok(()) | Err(Error::Unknown) => {}
                Err(Error::Conflict) => continue, // re-read before the next attempt
                Err(e) => return Err(e),
            }
            let after = self.transport.read(&target.project)?;
            return match find(&after, &target) {
                Some(f) if f.superseded => Ok(()),
                _ => Err(Error::Unverified),
            };
        }
        Err(Error::Conflict)
    }
}

#[cfg(test)]
#[path = "supersede_tests.rs"]
mod tests;
