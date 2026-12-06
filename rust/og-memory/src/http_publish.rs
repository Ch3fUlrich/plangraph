//! Two conditional writes; the second stores only the first write's real receipt.
use super::{recall, Http, Request};
use crate::{
    io::{Error, Receipt, Saved},
    Validated,
};
use serde_json::{json, Value};

const RECORD: &str = "query rememberMemory($project: String, $kind: String, $slug: String,
 $content: String, $version: I32, $sourceType: String, $sourcePath: String,
 $sourceHash: String, $actor: String, $relationsJson: String) {
 insert MemoryRecord { project: $project, kind: $kind, slug: $slug, content: $content,
 version: $version, sourceType: $sourceType, sourcePath: $sourcePath,
 sourceHash: $sourceHash, actor: $actor, relationsJson: $relationsJson }
}";
const STATE: &str = "query saveMemoryState($project: String, $kind: String, $slug: String,
 $receiptJson: String, $superseded: Bool) {
 insert MemorySavedState { project: $project, kind: $kind, slug: $slug,
 receiptJson: $receiptJson, superseded: $superseded }
}";

fn receipt(response: &Value) -> Result<(&str, String), Error> {
    let value = &response["commit"];
    let id = value["graph_commit_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or(Error::Unknown)?;
    if !value["created_at"].is_number() || !value["graph_manifest_version"].is_number() {
        return Err(Error::Unknown);
    }
    Ok((id, value.to_string()))
}

#[cfg(all(test, unix))]
#[path = "http_supersede_tests.rs"]
mod supersede_tests;
#[cfg(all(test, unix))]
#[path = "http_publish_tests.rs"]
mod tests;

impl Http {
    pub(super) fn publish(&mut self, fact: &Validated, expected: &str) -> Result<Receipt, Error> {
        let e = fact.envelope();
        let params = json!({"project":e.project,"kind":e.kind,"slug":e.slug,
            "content":e.content,"version":e.version,"sourceType":e.source.r#type,
            "sourcePath":e.source.path,"sourceHash":e.source.hash,"actor":e.actor,
            "relationsJson":serde_json::to_string(&e.relations).map_err(|_| Error::Unverified)?});
        let publication = self.mutate(
            &Request {
                query: RECORD,
                params: &params,
            },
            expected,
        )?;
        let (commit, saved_receipt) = receipt(&publication)?;
        self.finish_publication(fact, &params, commit, &saved_receipt)
            .map_err(|cause| Error::PartialPublication {
                commit: commit.into(),
                cause: Box::new(cause),
            })
    }

    fn finish_publication(
        &mut self,
        fact: &Validated,
        params: &Value,
        commit: &str,
        saved_receipt: &str,
    ) -> Result<Receipt, Error> {
        let e = fact.envelope();
        // Verify the authoritative record without requiring its not-yet-written state.
        let records = self.post_snapshot(recall::RECORDS, &e.project, commit)?;
        let (read_commit, rows) = recall::rows(&records)?;
        let matches: Vec<_> = rows
            .iter()
            .filter(|r| r["project"] == e.project && r["kind"] == e.kind && r["slug"] == e.slug)
            .collect();
        if read_commit != commit
            || matches.len() != 1
            || !params
                .as_object()
                .ok_or(Error::Unverified)?
                .iter()
                .all(|(key, value)| matches[0].get(key) == Some(value))
        {
            return Err(Error::Unverified);
        }
        let state = self.mutate(
            &Request {
                query: STATE,
                params: json!({
            "project":e.project,"kind":e.kind,"slug":e.slug,
            "receiptJson":saved_receipt,"superseded":false}),
            },
            read_commit,
        )?;
        let (state_commit, _) = receipt(&state)?;
        let snapshot = self.read_at(&e.project, state_commit)?;
        let saved = snapshot
            .facts
            .iter()
            .find(|f| f.envelope.kind == e.kind && f.envelope.slug == e.slug)
            .ok_or(Error::Unverified)?;
        let saved_envelope =
            serde_json::to_value(&saved.envelope).map_err(|_| Error::Unverified)?;
        let written_envelope = serde_json::to_value(e).map_err(|_| Error::Unverified)?;
        if saved.superseded
            || saved.receipt.0 != saved_receipt
            || saved_envelope != written_envelope
        {
            return Err(Error::Unverified);
        }
        Ok(Receipt(saved_receipt.into()))
    }

    /// Conditional state write: keeps the record and its real receipt, sets the flag.
    pub(super) fn supersede(&mut self, fact: &Saved, expected: &str) -> Result<(), Error> {
        let e = &fact.envelope;
        let state = self.mutate(
            &Request {
                query: STATE,
                params: json!({
            "project":e.project,"kind":e.kind,"slug":e.slug,
            "receiptJson":fact.receipt.0,"superseded":true}),
            },
            expected,
        )?;
        let (commit, _) = receipt(&state)?;
        let snapshot = self.read_at(&e.project, commit)?;
        match snapshot
            .facts
            .iter()
            .find(|f| f.envelope.kind == e.kind && f.envelope.slug == e.slug)
        {
            Some(saved) if saved.superseded && saved.receipt == fact.receipt => Ok(()),
            _ => Err(Error::Unverified),
        }
    }
}
