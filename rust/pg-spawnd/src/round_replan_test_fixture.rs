use super::*;
use std::cell::RefCell;

#[derive(Default)]
pub(super) struct Fixture {
    pub(super) calls: RefCell<Vec<String>>,
    pub(super) fail_define_at: RefCell<Option<String>>,
    pub(super) fail_send: RefCell<bool>,
    pub(super) keys: RefCell<Vec<String>>,
    pub(super) sent_keys: RefCell<Vec<String>>,
    pub(super) validate_wire: bool,
    pub(super) claim_epochs: RefCell<std::collections::BTreeMap<String, u64>>,
    pub(super) findings_for: RefCell<Vec<String>>,
    pub(super) text_for: RefCell<Vec<String>>,
}
impl Fixture {
    pub(super) fn count(&self, prefix: &str) -> usize {
        self.calls
            .borrow()
            .iter()
            .filter(|c| c.starts_with(prefix))
            .count()
    }
}
impl Ports for Fixture {
    fn legs(&self) -> Result<Vec<Leg>, ToolError> {
        Ok(vec![
            leg("weak", 30.0, true, true),
            leg("strong-down", 90.0, true, false),
            leg("strong", 70.0, true, true),
            leg("not-planning", 99.0, false, true),
        ])
    }
    fn pr_files(&self, _pr: &str) -> Result<Vec<FileChange>, ToolError> {
        Ok(vec![
            change("a/one.rs", 900),
            change("a/two.rs", 800),
            change("b/three.rs", 100),
            change("Cargo.lock", 5000),
            change("x/types.generated.rs", 4000),
        ])
    }
    fn item_text(&self, item: &str) -> Result<String, ToolError> {
        self.text_for.borrow_mut().push(item.to_string());
        Ok("Why: w\nHow: h".into())
    }
    fn open_findings(&self, item: &str, pr: &str) -> Result<Vec<String>, ToolError> {
        self.findings_for
            .borrow_mut()
            .push(format!("{item} {pr}"));
        Ok(vec![
            "HIGH a/one.rs:3 keep\nverbatim".into(),
            "MED b/three.rs: two".into(),
        ])
    }
    fn plan(&self, leg: &Leg, input: &PlanInput) -> Result<Vec<Vec<String>>, ToolError> {
        self.calls.borrow_mut().push(format!(
            "plan {} {} files={} findings={} target={} text={}",
            leg.name,
            input.item,
            input.files.len(),
            input.findings.len(),
            input.target_lines,
            input.item_text.len()
        ));
        Ok(input.proposal.to_vec())
    }
    fn define_slice(&self, slice: &Slice) -> Result<(), ToolError> {
        if self.fail_define_at.borrow().as_deref() == Some(slice.key.as_str()) {
            return Err(parameter("keeper_down: define refused"));
        }
        self.calls
            .borrow_mut()
            .push(format!("define {}", slice.key));
        Ok(())
    }
    fn close_pr_unmerged(&self, pr: &str) -> Result<(), ToolError> {
        self.calls.borrow_mut().push(format!("close {pr}"));
        Ok(())
    }
    fn release_claim(&self, item: &str, epoch: u64) -> Result<(), ToolError> {
        self.calls
            .borrow_mut()
            .push(format!("release {item} {epoch}"));
        let mut claims = self.claim_epochs.borrow_mut();
        if claims.get(item) == Some(&epoch) {
            claims.remove(item);
        }
        Ok(())
    }
    fn send_routing(&self, key: &str, line: &str) -> Result<(), ToolError> {
        self.sent_keys.borrow_mut().push(key.to_string());
        if self.validate_wire {
            wire_tests::validate_wire(key, line)?;
        }
        if *self.fail_send.borrow() {
            return Err(parameter("routing_down: send refused"));
        }
        // A receiver drops a repeat of a key it has already taken.
        if self.keys.borrow().iter().any(|k| k == key) {
            return Ok(());
        }
        self.keys.borrow_mut().push(key.to_string());
        self.calls.borrow_mut().push(format!("route {line}"));
        Ok(())
    }
}
