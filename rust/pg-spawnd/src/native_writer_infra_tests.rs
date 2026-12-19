//! Fast-check failures caused only by the build infrastructure rerun the gate on the same head.
use super::*;
use serde_json::json;

/// Writer turns up to `commit_turns` each commit `head-<turn>`; fast checks answer from
/// `checks` in order, then pass.
struct Fake {
    turns: usize,
    commit_turns: usize,
    prompts: Vec<String>,
    checks: Vec<&'static str>,
    checked: Vec<String>,
    stamped: Vec<String>,
    waits: Vec<u32>,
    saved_busy: Vec<Value>,
    last_saved: Value,
    parked: Vec<Value>,
    placements: usize,
    selected_hosts: Vec<String>,
    reclaims: Vec<bool>,
}
fn fake(checks: Vec<&'static str>) -> Fake {
    Fake {
        turns: 0,
        commit_turns: usize::MAX,
        prompts: vec![],
        checks,
        checked: vec![],
        stamped: vec![],
        waits: vec![],
        saved_busy: vec![],
        last_saved: Value::Null,
        parked: vec![],
        placements: 0,
        selected_hosts: vec![],
        reclaims: vec![],
    }
}
impl Driver for Fake {
    fn end_cargo_target(&mut self, reclaim: bool) {
        self.reclaims.push(reclaim);
    }

    fn prepare(&mut self) -> Result<String, String> {
        Ok("base".into())
    }
    fn refresh_base(&mut self) -> Result<String, String> {
        Ok("base".into())
    }
    fn disk_free(&mut self) -> Result<crate::native_writer::DiskSample, String> {
        Ok(crate::native_writer::DiskSample::fixture(50))
    }
    fn execute(&mut self, _: Option<&str>, prompt: &str) -> Result<String, String> {
        self.turns += 1;
        self.prompts.push(prompt.into());
        Ok("session".into())
    }
    fn head(&mut self) -> Result<String, String> {
        let turn = self.turns.min(self.commit_turns);
        Ok(if turn == 0 {
            "base".into()
        } else {
            format!("head-{turn}")
        })
    }
    fn has_commits_beyond(&mut self, base: &str, head: &str) -> Result<bool, String> {
        Ok(base != head)
    }
    fn fast_checks(&mut self, head: &str) -> Result<(), String> {
        self.checked.push(head.into());
        if !self.checks.is_empty() {
            return Err(self.checks.remove(0).into());
        }
        self.stamped.push(head.into());
        Ok(())
    }
    fn place_fast_checks(&mut self, _: &Value) -> Option<Value> {
        self.placements += 1;
        Some(json!({"host":"idle","remote":"idle","reason":"spare capacity"}))
    }
    fn fast_checks_at(&mut self, head: &str, placement: &Value) -> Result<(), String> {
        assert_ne!(self.last_saved["writer_place_released"], true);
        self.selected_hosts
            .push(placement["host"].as_str().unwrap().into());
        self.fast_checks(head)
    }
    fn stamped(&mut self, head: &str) -> bool {
        self.stamped.iter().any(|h| h == head)
    }
    fn review(&mut self, head: &str, _: Option<&Value>) -> Result<Value, String> {
        assert!(self.last_saved["review_wait_started"].is_number());
        Ok(json!({"verdict":"ACCEPT","head":head,"run_id":"run-review","text":"VERDICT: ACCEPT\n"}))
    }
    fn gates(&mut self) -> Result<(), String> {
        Ok(())
    }
    fn infra_wait(&mut self, attempt: u32) {
        self.waits.push(attempt);
        self.parked.push(self.last_saved.clone());
    }
    fn save(&mut self, record: &Value) -> Result<(), String> {
        self.last_saved = record.clone();
        if record["fast_checks"]["status"] == "busy" && record["ended"].is_null() {
            self.saved_busy.push(record["fast_checks"].clone());
        }
        Ok(())
    }
}

#[test]
fn terminal_failure_reclaims_the_writer_target() {
    let mut driver = Fake {
        commit_turns: 0,
        ..fake(vec![])
    };
    let record = run(&mut driver, json!({}), "brief");
    assert_eq!(record["status"], "failed");
    assert_eq!(driver.reclaims, [true]);
}

const SLOT: &str = "fast checks: all 2 cargo pool slots are busy; timed out after 30s";

#[test]
fn a_slot_timeout_reruns_the_gate_on_the_same_head_without_a_writer_turn() {
    let mut driver = fake(vec![SLOT]);
    let record = run(&mut driver, json!({}), "brief");
    assert_eq!(record["exit_code"], 0, "{record}");
    assert_eq!(driver.turns, 1, "no follow-up turn: {:?}", driver.prompts);
    assert_eq!(driver.checked, vec!["head-1", "head-1"]);
    assert_eq!(driver.waits, vec![1]);
    assert_eq!(driver.placements, 1);
    assert_eq!(driver.selected_hosts, ["idle", "idle"]);
    assert_eq!(
        record["fast_check_placements"]["head-1"]["reason"],
        "spare capacity"
    );
    assert_eq!(record["fast_check_infra_reruns"], 1);
    assert_eq!(record["final_head"], "head-1");
}

#[test]
fn a_test_failure_still_sends_the_writer_a_follow_up() {
    let mut driver = fake(vec!["test result: FAILED. 1 passed; 1 failed"]);
    let record = run(&mut driver, json!({}), "brief");
    assert_eq!(record["exit_code"], 0, "{record}");
    assert_eq!(driver.turns, 2);
    assert!(driver.prompts[1].contains("The fast checks failed on your head head-1"));
    assert!(driver.waits.is_empty());
}

#[test]
fn a_slot_that_stays_busy_ends_gate_unavailable_never_no_commit_and_resume_checks_again() {
    let mut driver = Fake {
        commit_turns: 1,
        ..fake(vec![SLOT; INFRA_RERUNS as usize + 1])
    };
    let record = run(&mut driver, json!({}), "brief");
    let reason = record["reason"].as_str().unwrap();
    assert!(
        reason.starts_with("gate_unavailable: cargo pool slots are busy on head-1"),
        "{reason}"
    );
    assert_eq!(record["result"], "BLOCKED");
    assert_eq!(record["fast_checks"]["status"], "unavailable");
    assert_eq!(driver.turns, 1);
    // A resume whose turn leaves the head unchanged reruns the gate on it instead of
    // answering no_commit.
    let record = run_resume(&mut driver, record, "session", "resume");
    assert_eq!(record["exit_code"], 0, "{record}");
    assert_eq!(driver.turns, 2);
    assert_eq!(driver.stamped, vec!["head-1"]);
}

#[test]
fn infra_cause_names_only_infrastructure_refusals() {
    assert_eq!(infra_cause(SLOT), Some("cargo pool slots are busy"));
    assert_eq!(
        infra_cause("cargo lease unavailable: CargoLeaseTimeout"),
        Some("cargo lease unavailable")
    );
    assert_eq!(
        infra_cause(&format!("{SLOT}\nerror[E0308]: mismatched types")),
        None
    );
    assert_eq!(infra_cause("check_file_size.py: too large"), None);
}

// The host's exit-code marker takes precedence over text in a holder label.
const BUSY: &str = "fast_checks_busy: slot held by FAILED-fixture";

#[test]
fn busy_fast_checks_rerun_without_a_writer_turn() {
    let mut driver = fake(vec![BUSY]);
    let record = run(&mut driver, json!({}), "brief");
    assert_eq!(record["exit_code"], 0, "{record}");
    assert_eq!(driver.turns, 1);
    assert_eq!(driver.checked, ["head-1", "head-1"]);
    assert_eq!(record["review"]["verdict"], "ACCEPT");
    assert!(record["review_wait_started"].is_null());
    assert_eq!(driver.parked[0]["writer_place_released"], true);
    let waiting = &driver.parked[0]["capacity_wait"];
    assert_eq!(waiting["phase"], "fast-checks");
    assert_eq!(waiting["host"], "idle");
    assert_eq!(waiting["reason"], BUSY);
    assert!(waiting["since"].is_number());
    assert!(record["capacity_wait"].is_null());
    assert_ne!(record["writer_place_released"], true);
    assert_eq!(
        driver.saved_busy,
        [json!({"head":"head-1", "status":"busy", "output":BUSY})]
    );
}

#[test]
fn busy_fast_checks_end_the_run_after_three_tries_and_can_resume() {
    let mut driver = Fake {
        commit_turns: 1,
        ..fake(vec![BUSY; 3])
    };
    let record = run(&mut driver, json!({}), "brief");
    assert_eq!(record["exit_code"], 7, "{record}");
    assert_eq!(record["reason"], BUSY);
    assert_eq!(record["result"], "BLOCKED");
    assert_eq!(record["fast_checks"]["status"], "busy");
    assert_eq!(record["review"]["verdict"], "ACCEPT");
    assert_eq!(record["review"]["head"], "head-1");
    assert!(record["status_line"].is_null(), "{record}");
    assert_eq!(driver.turns, 1);
    assert_eq!(driver.checked, ["head-1"; 3]);
    assert_eq!(driver.saved_busy.len(), 3);

    let resumed = run_resume(&mut driver, record, "session", "resume");
    assert_eq!(resumed["exit_code"], 0, "{resumed}");
    assert_eq!(resumed["review_rounds"], 1);
    assert_eq!(driver.turns, 2);
    assert_eq!(driver.stamped, ["head-1"]);
}

#[test]
fn a_remote_pool_without_check_slots_retries_the_same_head_on_the_writer() {
    let refusal = "fast_checks_busy: the cargo pool has 1 slot and none is reserved for checks; nothing to wait for";
    let mut driver = fake(vec![refusal]);
    let record = run(&mut driver, json!({"host":"writer"}), "brief");
    assert_eq!(record["exit_code"], 0, "{record}");
    assert_eq!(driver.turns, 1);
    assert_eq!(driver.checked, ["head-1", "head-1"]);
    assert_eq!(driver.selected_hosts, ["idle", "writer"]);
    assert!(driver.waits.is_empty());
    let placement = &record["fast_check_placements"]["head-1"];
    assert_eq!(placement["host"], "writer");
    assert!(placement["remote"].is_null());
    assert_eq!(placement["fallback_from"], "idle");
}

#[test]
fn remote_check_exhausting_its_slot_wait_uses_the_writers_lease() {
    let timed_out = "fast_checks_busy: cargo pool busy: nothing checked; no receipt for head-1\nfast-checks: slot 1 held by another-run pid=42 for 900 s";
    let mut driver = fake(vec![timed_out]);
    // The local check has a private lease and succeeds on the same head.
    let result = run(&mut driver, json!({"host":"writer"}), "brief");
    assert_eq!(result["exit_code"], 0, "{result}");
    assert_eq!(driver.selected_hosts, ["idle", "writer"]);
    assert_eq!(driver.stamped, ["head-1"]);
    assert!(driver.waits.is_empty());
}

/// A loaded remote host retries on the writer's host with the same head.
#[test]
fn remote_check_timing_out_under_load_retries_on_the_writer() {
    let mut driver = fake(vec![
        "fast_checks_busy: host_busy: affected-tests timed out",
    ]);
    let result = run(&mut driver, json!({"host":"writer"}), "brief");
    assert_eq!(result["exit_code"], 0, "{result}");
    assert_eq!(driver.selected_hosts, ["idle", "writer"]);
    assert_eq!(driver.checked, ["head-1", "head-1"]);
    assert_eq!(driver.stamped, ["head-1"]);
    assert!(driver.waits.is_empty());
}
