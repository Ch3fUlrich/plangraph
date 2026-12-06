use crate::io::{Error, Memory, MockTransport, Receipt, Snapshot, Transport};
use crate::{validate, Capabilities, Envelope, Validated};

fn setup() -> (Memory<MockTransport>, Envelope, Capabilities) {
    (
        Memory::new(MockTransport::default()),
        crate::tests::fact(),
        Capabilities::from_schema(include_str!("../tests/fixtures/memory.pg")),
    )
}
fn second_version(e: &Envelope) -> Envelope {
    let mut next = e.clone();
    next.content = "Use typed facts, second version".into();
    next.source.hash = "h2".into();
    next
}
#[test]
fn later_fact_with_same_slug_supersedes_and_keeps_history() {
    let (mut m, e, c) = setup();
    m.remember(&e.project, &e, &c).unwrap();
    let next = second_version(&e);
    m.remember(&next.project, &next, &c).unwrap();
    let recall = m.recall("global").unwrap();
    assert_eq!(recall.saved.len(), 1);
    assert_eq!(recall.saved[0].content, next.content);
    assert_eq!(recall.superseded.len(), 1);
    assert_eq!(recall.superseded[0].content, e.content);
    assert_eq!(recall.superseded[0].slug, super::revision_slug(&e));
    assert_eq!(m.transport.writes, 4);
    m.remember(&next.project, &next, &c).unwrap();
    assert_eq!(
        m.transport.writes, 4,
        "replay of the current fact writes nothing"
    );
}
#[test]
fn changed_kind_supersedes_the_earlier_record_in_place() {
    let (mut m, e, c) = setup();
    m.remember(&e.project, &e, &c).unwrap();
    let mut next = e.clone();
    next.kind = "Rule".into();
    m.remember(&next.project, &next, &c).unwrap();
    let recall = m.recall("global").unwrap();
    assert_eq!((recall.saved.len(), recall.superseded.len()), (1, 1));
    assert_eq!(recall.saved[0].kind, "Rule");
    let old = &recall.superseded[0];
    assert_eq!(
        (old.kind.as_str(), old.slug.as_str()),
        ("Decision", e.slug.as_str())
    );
}
#[test]
fn interrupted_archive_resumes_without_duplicate_revisions() {
    let (mut m, e, c) = setup();
    m.remember(&e.project, &e, &c).unwrap();
    // A crash after the revision copy and before its flag leaves the copy current.
    let mut copy = e.clone();
    copy.slug = super::revision_slug(&e);
    m.remember(&copy.project, &copy, &c).unwrap();
    let next = second_version(&e);
    m.remember(&next.project, &next, &c).unwrap();
    let recall = m.recall("global").unwrap();
    assert_eq!((recall.saved.len(), recall.superseded.len()), (1, 1));
    assert_eq!(m.transport.facts.len(), 2);
}
#[test]
fn revision_slug_is_short_stable_and_digit_free_in_its_suffix() {
    let (_, mut e, c) = setup();
    e.slug = "operator-orders-20261112-writers-seats-and-more".into();
    let slug = super::revision_slug(&e);
    assert!(slug.len() <= 39, "{slug}");
    assert!(crate::slug_ok(&slug));
    assert_eq!(slug, super::revision_slug(&e));
    let suffix = slug.rsplit("-rev-").next().unwrap();
    assert_eq!(suffix.len(), 8);
    assert!(suffix.bytes().all(|b| (b'a'..=b'p').contains(&b)));
    e.slug = slug;
    assert!(validate(&e, &c).is_ok());
    e.content = "other".into();
    assert_ne!(super::revision_slug(&e), e.slug);
}

/// Forwards reads and commits but has no supersede support.
struct NoSupersede(MockTransport);
impl Transport for NoSupersede {
    fn read(&mut self, project: &str) -> Result<Snapshot, Error> {
        self.0.read(project)
    }
    fn commit(&mut self, fact: &Validated, expected: &str) -> Result<Receipt, Error> {
        self.0.commit(fact, expected)
    }
}
#[test]
fn transport_without_supersede_refuses_the_update_and_keeps_the_current_fact() {
    let (_, e, c) = setup();
    let mut m = Memory::new(NoSupersede(MockTransport::default()));
    m.remember(&e.project, &e, &c).unwrap();
    let next = second_version(&e);
    assert_eq!(
        m.remember(&next.project, &next, &c),
        Err(Error::Unavailable)
    );
    let recall = m.recall("global").unwrap();
    assert!(recall.saved.iter().any(|f| f.content == e.content));
    assert!(recall.saved.iter().all(|f| f.content != next.content));
}
#[test]
fn outage_during_archive_writes_nothing_more() {
    let (mut m, e, c) = setup();
    m.remember(&e.project, &e, &c).unwrap();
    m.transport.outage = true;
    let next = second_version(&e);
    assert_eq!(m.remember(&next.project, &next, &c), Err(Error::Outage));
    m.transport.outage = false;
    assert_eq!(m.recall("global").unwrap().saved[0].content, e.content);
}
