use super::*;
use std::cell::RefCell;

/// Name returned by the fake GitHub diff. The runner is classified by path without opening it.
pub(super) const SHARED_RUNNER: &str = concat!("tools/", "affected_tests", ".py");

/// Answers every command like the real tools and records `<tool> <args>`.
#[derive(Default)]
pub(crate) struct Recorder {
    pub(crate) calls: RefCell<Vec<String>>,
    pub(crate) defined: RefCell<Vec<Value>>,
    pub(crate) known: RefCell<Vec<String>>,
    pub(crate) close_fails: RefCell<bool>,
    pub(crate) bus_queues: RefCell<bool>,
    pub(crate) bus_incomplete: RefCell<bool>,
    pub(crate) split_by_area: bool,
    pub(crate) expect_check_failures: bool,
    pub(crate) incomplete_plan: RefCell<bool>,
    pub(crate) group_runner_with_source: bool,
    pub(crate) planner_wait_status: Option<&'static str>,
}
impl Recorder {
    pub(crate) fn count(&self, prefix: &str) -> usize {
        self.calls
            .borrow()
            .iter()
            .filter(|c| c.starts_with(prefix))
            .count()
    }
}
impl Exec for Recorder {
    fn run(&self, tool: Tool, args: &[String]) -> Result<String, ToolError> {
        self.calls
            .borrow_mut()
            .push(format!("{tool:?} {}", args.join(" ")));
        let word = |n: usize| args.get(n).map(String::as_str).unwrap_or("");
        match (tool, word(0), word(1)) {
            // The route lists the weaker leg first: the scores decide the planner.
            (Tool::Spawner, "route", _) => Ok(json!({"legs":[
                {"id":"first-listed", "roles":["implement","orchestrate"]},
                {"id":"strongest", "roles":["orchestrate"]},
                {"id":"a-just-below", "roles":["orchestrate"]},
                {"id":"unscored", "roles":["orchestrate"]},
                {"id":"review-only", "roles":["review"]}],
                "leg_scores":{"first-listed":10.0, "strongest":46.8, "a-just-below":46.0,
                    "unscored":null, "review-only":99.0}})
            .to_string()),
            (Tool::Spawner, "spawn", _) => {
                let option = |name| &args[args.iter().position(|arg| arg == name).unwrap() + 1];
                assert_eq!(option("--role"), "orchestrate");
                assert_eq!(option("--leg"), "strongest");
                assert!(args.iter().any(|arg| arg == "--leg-only"));
                let prompt = std::fs::read_to_string(option("--prompt-file")).unwrap();
                assert!(prompt.contains("Why: w") && prompt.contains("a/one.rs"));
                assert!(!prompt.contains("Cargo.lock"));
                if self.expect_check_failures {
                    assert!(prompt.contains("\"cause\":\"fast_check\""));
                    assert!(prompt.contains("\"failing_checks\":5"));
                }
                if self.split_by_area {
                    assert!(prompt.contains("HIGH t") && prompt.contains("b/two.rs"));
                    assert!(prompt.contains(SHARED_RUNNER));
                }
                if let Some(status) = self.planner_wait_status {
                    return Ok(json!({"status":status,"run_id":"run-planner"}).to_string());
                }
                let slices = if *self.incomplete_plan.borrow() {
                    json!([["a/one.rs"], [SHARED_RUNNER]])
                } else if self.group_runner_with_source {
                    json!([["a/one.rs", SHARED_RUNNER], ["b/two.rs"]])
                } else if self.split_by_area {
                    json!([["a/one.rs"], ["b/two.rs"], [SHARED_RUNNER]])
                } else {
                    json!([["a/one.rs"], ["a/two.rs"]])
                };
                let shared = if self.split_by_area && !self.group_runner_with_source {
                    vec![SHARED_RUNNER]
                } else {
                    vec![]
                };
                Ok(
                    json!({"status":"completed","ended":1,"run_id":"run-planner",
                        "chosen_leg":{"id":"strongest"},"stdout_tail":format!("REPLAN: {}", json!({
                        "slices": slices, "shared_test_execution":shared
                    }))})
                    .to_string(),
                )
            }
            (Tool::Spawner, "cancel", "run-planner") => {
                Ok(json!({"status":"cancelled","run_id":"run-planner","exit_code":1}).to_string())
            }
            (Tool::Gh, "pr", "view") if self.split_by_area => Ok(json!({"files":[
                {"path":"a/one.rs", "additions":700, "deletions":200},
                {"path":"b/two.rs", "additions":80, "deletions":0},
                {"path":SHARED_RUNNER, "additions":30, "deletions":0},
                {"path":"Cargo.lock", "additions":9000, "deletions":0}]})
            .to_string()),
            (Tool::Gh, "pr", "view") => Ok(json!({"files":[
                {"path":"a/one.rs", "additions":700, "deletions":200},
                {"path":"a/two.rs", "additions":800, "deletions":0},
                {"path":"Cargo.lock", "additions":9000, "deletions":0}]})
            .to_string()),
            (Tool::Gh, "pr", "close") if *self.close_fails.borrow() => {
                Err(parameter("replan_gh_failed: gh down"))
            }
            (Tool::Gh, "pr", "close") => Ok(String::new()),
            (Tool::Keeper, "--json", "show") if args[2] == "p:I" => Ok(json!({"key":"p:I",
                "kind":"lane", "track":"T3", "owner":"alice", "description":"Why: w\nHow: h"})
            .to_string()),
            (Tool::Keeper, "--json", "show") if self.known.borrow().contains(&args[2]) => {
                Ok("{}".into())
            }
            (Tool::Keeper, "--json", "show") => Err(parameter("not found")),
            (Tool::Keeper, "define", "--file") => {
                let body: Value =
                    serde_json::from_slice(&std::fs::read(&args[2]).unwrap()).unwrap();
                let item = body["items"][0].clone();
                self.known.borrow_mut().push(format!(
                    "{}:{}",
                    item["project"].as_str().unwrap(),
                    item["id"].as_str().unwrap()
                ));
                self.defined.borrow_mut().push(item);
                Ok(String::new())
            }
            (Tool::Bus, "send", "--msg-id") if *self.bus_queues.borrow() => {
                Ok(format!("queued {} (will retry)", args[2]))
            }
            (Tool::Bus, "send", "--msg-id") if *self.bus_incomplete.borrow() => {
                Ok(format!("sent {} seq=None", args[2]))
            }
            (Tool::Bus, "send", "--msg-id") => Ok(format!("sent {} seq=1", args[2])),
            _ => panic!("unexpected command {tool:?} {args:?}"),
        }
    }
}
