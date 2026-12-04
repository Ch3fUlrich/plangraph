use super::{attempt, pushed, Refusal};
use pg_train_model::{Binding, Evidence, GoRow, Model};

#[path = "../../../test_support/python.rs"]
mod test_python;

const PROJECT: &str = "plangraph";
const DELIVERED: &str = "plangraph:PART-KEY";
const COLLIDING_ID: &str = "D-41";
const RETRY_ID: &str = "D-42";

// The fixture passes the snapshot supplied by the protected reader. The keeper
// reads rows, decides their grammar and extracts their PR and head binding.
const READ_BOUND_ROW: &str = r#"
import sys
from pathlib import Path
from tempfile import TemporaryDirectory
from plangraph.keeper.evidence_decisions import DecisionsAdapter
from plangraph.keeper.store_runs import go_row_check
from plangraph.keeper.store_waiver import _go_binding, _go_statement

snapshot, decision_id, project, train, head, delivered = sys.argv[1:]
with TemporaryDirectory() as directory:
    path = Path(directory) / 'DECISIONS.md'
    path.write_text('| ID | project | decision | by | why |\n' + snapshot, encoding='utf-8')
    with DecisionsAdapter(path).snapshot() as reader:
        rows = reader._rows_strict().get(decision_id, [])
        fields = reader.fields(decision_id)
        cell = reader.text(decision_id)
        if not rows:
            print('missing')
        elif (len(rows) == 1 and fields.get('project') == project and fields.get('id') == decision_id
              and go_row_check(cell, delivered=[delivered], deferred=['plangraph:DEFERRED'])[0]
              and _go_binding(_go_statement(cell), project) == (int(train), head)):
            print('bound')
            print(rows[0])
        else:
            print('unbound')
"#;

#[derive(Debug, PartialEq, Eq)]
enum ReadBack {
    Missing,
    Unbound,
    Bound(String),
}

fn read_back(snapshot: &str, id: &str, binding: Binding) -> ReadBack {
    let output = test_python::command()
        .args([
            "-c",
            READ_BOUND_ROW,
            snapshot,
            id,
            PROJECT,
            &binding.train.to_string(),
            &format!("{:040x}", binding.head),
            DELIVERED,
        ])
        .output()
        .expect("run the offline keeper reader");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    // Python uses platform line endings when printing from the fixture reader.
    let output = String::from_utf8(output.stdout)
        .unwrap()
        .replace("\r\n", "\n");
    match output.strip_suffix('\n').unwrap() {
        "missing" => ReadBack::Missing,
        "unbound" => ReadBack::Unbound,
        reply => ReadBack::Bound(reply.strip_prefix("bound\n").unwrap().to_owned()),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum PublisherRefusal {
    Verification(Refusal),
    CompetingDecision,
    ProposedRowUnbound,
    ReadBackMismatch,
    StaleAuthorization,
}

#[derive(Debug)]
struct Submitted<'a> {
    receipt: Receipt<'a>,
    evidence: Evidence,
    authorization: GoRow,
    expected_snapshot: String,
}

#[derive(Debug)]
struct Receipt<'a> {
    id: &'a str,
    row: &'a str,
    binding: Binding,
}

// Only the simulated protected branch changes before read-back. Submitting a
// row against a stale snapshot or an occupied D-id cannot overwrite it.
fn submit<'a>(
    model: &Model,
    evidence: Evidence,
    seen: &str,
    protected: &mut String,
    id: &'a str,
    row: &'a str,
) -> Result<Submitted<'a>, PublisherRefusal> {
    let authorization = model
        .clone()
        .publish_go(evidence)
        .map_err(PublisherRefusal::Verification)?;
    let binding = authorization.binding();
    if seen != protected || read_back(seen, id, binding) != ReadBack::Missing {
        return Err(PublisherRefusal::CompetingDecision);
    }
    let mut candidate = seen.to_owned();
    if !candidate.is_empty() && !candidate.ends_with('\n') {
        candidate.push('\n');
    }
    candidate.push_str(row);
    candidate.push('\n');
    if read_back(&candidate, id, binding) != ReadBack::Bound(row.to_owned()) {
        return Err(PublisherRefusal::ProposedRowUnbound);
    }
    protected.clone_from(&candidate);
    Ok(Submitted {
        receipt: Receipt { id, row, binding },
        evidence,
        authorization,
        expected_snapshot: candidate,
    })
}

impl<'a> Submitted<'a> {
    fn confirm(self, model: &mut Model, protected: &str) -> Result<Receipt<'a>, PublisherRefusal> {
        let mut candidate = model.clone();
        let current = candidate
            .publish_go(self.evidence)
            .map_err(PublisherRefusal::Verification)?;
        if current != self.authorization {
            return Err(PublisherRefusal::StaleAuthorization);
        }
        let receipt = self.receipt;
        if !protected.starts_with(&self.expected_snapshot)
            || read_back(protected, receipt.id, receipt.binding)
                != ReadBack::Bound(receipt.row.to_owned())
        {
            return Err(PublisherRefusal::ReadBackMismatch);
        }
        *model = candidate;
        Ok(receipt)
    }
}

fn serialized_rows() -> (&'static str, &'static str, &'static str) {
    let mut rows = include_str!("../fixtures/serialized_go_rows.txt").lines();
    (
        rows.next().unwrap(),
        rows.next().unwrap(),
        rows.next().unwrap(),
    )
}

#[test]
fn protected_publication_receipts_preserve_the_serialized_row_id_and_binding() {
    let (mut model, evidence) = pushed();
    let (row, _, _) = serialized_rows();
    let mut protected = String::new();
    let submitted = submit(&model, evidence, "", &mut protected, COLLIDING_ID, row).unwrap();
    assert_eq!(model.clone().land(evidence.replay), Err(Refusal::GoMissing));
    let receipt = submitted.confirm(&mut model, &protected).unwrap();
    assert_eq!(receipt.id, COLLIDING_ID);
    assert_eq!(receipt.row, row);
    assert_eq!(receipt.binding, evidence.replay);
    assert_eq!(protected, format!("{row}\n"));
    assert!(model.land(evidence.replay).is_ok());
}

#[test]
fn protected_publication_refuses_a_collision_and_keeps_the_competitor_on_retry() {
    let (mut model, evidence) = pushed();
    let (row, retry, competing) = serialized_rows();
    let occupied = format!("{competing}\n");
    let mut protected = occupied.clone();
    for snapshot in ["", &occupied] {
        assert_eq!(
            submit(
                &model,
                evidence,
                snapshot,
                &mut protected,
                COLLIDING_ID,
                row
            )
            .unwrap_err(),
            PublisherRefusal::CompetingDecision
        );
        assert_eq!(protected, occupied);
    }
    let submitted = submit(&model, evidence, &occupied, &mut protected, RETRY_ID, retry).unwrap();
    let receipt = submitted.confirm(&mut model, &protected).unwrap();
    assert_eq!(
        (receipt.id, receipt.row, receipt.binding),
        (RETRY_ID, retry, evidence.replay)
    );
    assert_eq!(protected, format!("{competing}\n{retry}\n"));
}

#[test]
fn protected_publication_refuses_unbound_rows_and_unbacked_scope() {
    let (model, evidence) = pushed();
    let (row, retry, competing) = serialized_rows();
    let wrong_head = row.replacen(
        &format!("GO-HEAD {:040x}", evidence.replay.head),
        &format!("GO-HEAD {:040x}", evidence.replay.head + 1),
        1,
    );
    let wrong_project = row.replacen("| plangraph |", "| example |", 1);
    let wrong_pr = row.replacen("GO #1 ", "GO #2 ", 1);
    let aliased_id = row.replacen("| D-41 |", "| D-041 |", 1);
    let punctuation = row.replace(DELIVERED, &format!("{DELIVERED}."));
    let deferred = row.replace(DELIVERED, "plangraph:DEFERRED");
    let unbacked = row.replace(DELIVERED, "plangraph:UNBACKED");
    let mut protected = String::new();
    for invalid in [
        retry,
        competing,
        &wrong_head,
        &wrong_project,
        &wrong_pr,
        &aliased_id,
        &punctuation,
        &deferred,
        &unbacked,
    ] {
        assert_eq!(
            submit(&model, evidence, "", &mut protected, COLLIDING_ID, invalid).unwrap_err(),
            PublisherRefusal::ProposedRowUnbound,
            "{invalid}"
        );
        assert!(protected.is_empty());
    }
}

#[test]
fn protected_publication_refuses_a_missing_changed_or_duplicate_read_back() {
    let (model, evidence) = pushed();
    let (row, _, competing) = serialized_rows();
    for snapshot in [
        String::new(),
        format!("{competing}\n"),
        format!("{row}\n{row}\n"),
        format!("```md\n{row}\n```\n"),
        row.replace("example-part", "changed-part"),
    ] {
        let mut current = model.clone();
        let mut protected = String::new();
        let submitted = submit(&current, evidence, "", &mut protected, COLLIDING_ID, row).unwrap();
        assert_eq!(
            submitted.confirm(&mut current, &snapshot).unwrap_err(),
            PublisherRefusal::ReadBackMismatch,
            "{snapshot:?}"
        );
        assert_eq!(current.land(evidence.replay), Err(Refusal::GoMissing));
    }
}

#[test]
fn protected_publication_refuses_a_stale_retry_or_read_back() {
    let (mut model, evidence) = pushed();
    let (row, retry, competing) = serialized_rows();
    let mut protected = String::new();
    let submitted = submit(&model, evidence, "", &mut protected, COLLIDING_ID, row).unwrap();
    model
        .observe_attempt(evidence.replay, attempt(1, 2))
        .unwrap();
    assert_eq!(
        submitted.confirm(&mut model, &protected).unwrap_err(),
        PublisherRefusal::Verification(Refusal::AttemptStale)
    );

    let occupied = format!("{competing}\n");
    protected = occupied.clone();
    assert_eq!(
        submit(&model, evidence, &occupied, &mut protected, RETRY_ID, retry).unwrap_err(),
        PublisherRefusal::Verification(Refusal::AttemptStale)
    );
    assert_eq!(protected, occupied);
    assert_eq!(model.land(evidence.replay), Err(Refusal::GoMissing));
}

#[test]
fn protected_publication_refuses_read_back_after_a_new_main_observation() {
    let (mut model, evidence) = pushed();
    let (row, _, _) = serialized_rows();
    let mut protected = String::new();
    let submitted = submit(&model, evidence, "", &mut protected, COLLIDING_ID, row).unwrap();
    model.observe_main(super::main_run(2, evidence.replay.base, true));
    assert_eq!(
        submitted.confirm(&mut model, &protected).unwrap_err(),
        PublisherRefusal::StaleAuthorization
    );
    assert_eq!(model.land(evidence.replay), Err(Refusal::GoMissing));
}
