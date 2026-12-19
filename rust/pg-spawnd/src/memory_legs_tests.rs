use super::*;
use pg_worker_core::run::record::Status;
use std::{cell::RefCell, collections::BTreeMap};

struct Fake {
    reply: Result<(i32, String, String), String>,
    calls: RefCell<Vec<Vec<String>>>,
}
impl Fake {
    fn new(reply: Result<(i32, &str, &str), &str>) -> Self {
        Self {
            reply: reply
                .map(|(c, o, e)| (c, o.to_string(), e.to_string()))
                .map_err(str::to_string),
            calls: RefCell::new(vec![]),
        }
    }
}
impl Runner for Fake {
    fn run(&self, args: &[&str]) -> Result<(i32, String, String), String> {
        self.calls
            .borrow_mut()
            .push(args.iter().map(|s| s.to_string()).collect());
        self.reply.clone()
    }
}
fn args(role: &str) -> Args {
    json!({"role":role,"card":{"key":"plangraph:OG-MEM-LEGS","repo":"/srv/code/other"}})
        .as_object()
        .unwrap()
        .clone()
}
fn gemini() -> Value {
    json!({"family":"gemini","model":"g"})
}
fn launch(stdin: Option<String>) -> LaunchSpec {
    LaunchSpec {
        max_request_tokens: None,
        split_inline_diff: false,
        argv: vec!["native".into(), "--model".into(), "g".into()],
        cwd: ".".into(),
        env: BTreeMap::from([("A".to_string(), "b".to_string())]),
        stdin: stdin.or(Some("Do the task.".into())),
        prompt: Some("Do the task.".into()),
        warnings: None,
        events: None,
    }
}
const BRIEF: &str = "OG-MEMORY RECALL commits=global@c1,plangraph@c1 facts=1 shown=1\n- [Rule plangraph] rust-only: Rust\n";

#[test]
fn off_by_default_and_flag_turns_it_on() {
    assert!(!enabled(None, &Value::Null));
    assert!(enabled(None, &json!({"og_memory_legs":"on"})));
    assert!(!enabled(Some("off"), &json!({"og_memory_legs":"on"})));
    assert!(enabled(Some("on"), &Value::Null));
}
#[test]
fn scope_is_the_card_project_then_the_repo_then_global() {
    assert_eq!(project(&args("implement")), "plangraph");
    let repo = json!({"card":{"repo":"/srv/code/Great-Wiki/"}})
        .as_object()
        .unwrap()
        .clone();
    assert_eq!(project(&repo), "great-wiki");
    let none = json!({"card":{}}).as_object().unwrap().clone();
    assert_eq!(project(&none), "global");
    let routing = json!({"card":{"key":"routing-x:K"}})
        .as_object()
        .unwrap()
        .clone();
    assert_eq!(project(&routing), "global");
}
#[test]
fn applies_only_to_non_review_runs_on_non_claude_legs_when_on() {
    assert_eq!(
        applies(&args("implement"), &gemini(), true),
        Some("plangraph".into())
    );
    assert_eq!(applies(&args("review"), &gemini(), true), None);
    // Production writer legs carry `claude`; review records also use `anthropic`.
    for family in CLAUDE_FAMILIES {
        assert_eq!(
            applies(&args("implement"), &json!({"family":family}), true),
            None,
            "{family}"
        );
    }
    assert_eq!(
        applies(&args("implement"), &json!({"family":"openai"}), true),
        Some("plangraph".into())
    );
    assert_eq!(applies(&args("implement"), &gemini(), false), None);
}
#[test]
fn recall_is_prepended_bounded_and_the_leg_gains_no_tool() {
    let fake = Fake::new(Ok((0, BRIEF, "")));
    let mut spec = launch(None);
    let before = (spec.argv.clone(), spec.env.clone(), spec.events.clone());
    inject(&args("implement"), &gemini(), &mut spec, true, &fake);
    let prompt = spec.prompt.clone().unwrap();
    assert!(prompt.starts_with(BRIEF));
    assert!(prompt.contains(SUBMIT_FILE));
    assert!(prompt.ends_with("Do the task."));
    assert_eq!(spec.stdin.as_deref(), Some(prompt.as_str()));
    assert_eq!(
        (spec.argv, spec.env, spec.events),
        before,
        "no MCP tool, argv or env entry"
    );
    assert_eq!(
        fake.calls.borrow()[0],
        ["brief", "--project", "plangraph", "--max-bytes", "6000"]
    );
}
#[test]
fn failed_or_empty_recall_is_a_banner_never_a_silent_success() {
    for reply in [
        Ok((1, "", "Outage\n")),
        Ok((0, "", "")),
        Err("OgMemoryMissing"),
    ] {
        let fake = Fake::new(reply);
        let mut spec = launch(None);
        inject(&args("implement"), &gemini(), &mut spec, true, &fake);
        let prompt = spec.prompt.unwrap();
        assert!(
            prompt.starts_with("OG-MEMORY RECALL UNAVAILABLE ("),
            "{prompt}"
        );
        assert!(!prompt.contains("facts="));
    }
    let fake = Fake::new(Ok((1, "", "Outage\n")));
    assert!(block("plangraph", Path::new(SUBMIT_FILE), &fake)
        .starts_with("OG-MEMORY RECALL UNAVAILABLE (Outage)"));
}
#[test]
fn stream_json_carrier_is_rewritten_and_off_leaves_the_prompt_alone() {
    let event = json!({"event":"user","message":{"content":"Do the task."}}).to_string();
    let fake = Fake::new(Ok((0, BRIEF, "")));
    let mut spec = launch(Some(event));
    inject(&args("implement"), &gemini(), &mut spec, true, &fake);
    let stdin: Value = serde_json::from_str(spec.stdin.as_deref().unwrap().trim()).unwrap();
    assert!(stdin["message"]["content"]
        .as_str()
        .unwrap()
        .starts_with(BRIEF));
    let mut off = launch(None);
    inject(&args("implement"), &gemini(), &mut off, false, &fake);
    assert_eq!(off.prompt.as_deref(), Some("Do the task."));
    assert_eq!(fake.calls.borrow().len(), 1);
}
#[test]
fn unrewritable_carrier_keeps_the_prompt_and_warns() {
    let fake = Fake::new(Ok((0, BRIEF, "")));
    let mut spec = launch(Some("something else".into()));
    inject(&args("implement"), &gemini(), &mut spec, true, &fake);
    assert_eq!(spec.prompt.as_deref(), Some("Do the task."));
    assert_eq!(spec.warnings.unwrap().len(), 1);
}
fn record(temp: &Path, id: &str, project: Option<&str>) -> RunRecord {
    let mut base = json!({"cwd":temp.to_string_lossy()});
    if let Some(p) = project {
        base[RECORD_PROJECT] = json!(p);
    }
    RunRecord::create(
        temp,
        id,
        "local",
        base.as_object().unwrap().clone(),
        Status::Running,
        1.0,
    )
    .unwrap()
}
#[test]
fn completed_run_submits_its_envelope_file_through_the_cli() {
    let temp = tempfile::tempdir().unwrap();
    let fake = Fake::new(Ok((
        2,
        "{\"verified\":1,\"blocked\":[[2,\"Refused(Secret)\"]]}\n",
        "",
    )));
    let mut without_file = record(temp.path(), "run-memorya", Some("plangraph"));
    after_run(&mut without_file, &fake);
    assert!(fake.calls.borrow().is_empty());
    std::fs::create_dir_all(temp.path().join(".og-memory")).unwrap();
    std::fs::write(temp.path().join(SUBMIT_FILE), "{}\n").unwrap();
    let mut off = record(temp.path(), "run-memoryb", None);
    after_run(&mut off, &fake);
    assert!(
        fake.calls.borrow().is_empty(),
        "no project: integration was off"
    );
    let mut on = record(temp.path(), "run-memoryc", Some("plangraph"));
    after_run(&mut on, &fake);
    let call = fake.calls.borrow()[0].clone();
    assert_eq!(&call[..3], ["submit", "--project", "plangraph"]);
    assert!(call[4].ends_with(SUBMIT_FILE));
    let submitted = on.get("og_memory_submit").unwrap();
    assert_eq!(submitted["code"], 2);
    assert_eq!(submitted["report"]["verified"], 1);
    assert!(
        temp.path().join(SUBMIT_FILE).is_file(),
        "the file is never deleted"
    );
}

/// A private project's envelope cannot enter shared project or global memory.
#[test]
fn alpha_regression_memory_submission_uses_public_scope() {
    let temp = tempfile::tempdir().unwrap();
    let fake = Fake::new(Ok((0, "{}", "")));
    let file = temp.path().join(SUBMIT_FILE);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, "{}\n").unwrap();
    let mut completed = record(temp.path(), "run-memoryd", Some("fixture-project"));
    after_run(&mut completed, &fake);
    assert!(fake.calls.borrow().is_empty());
}

#[test]
fn private_card_does_not_recall_global_memory() {
    let mut request = args("implement");
    request.get_mut("card").unwrap()["key"] = json!("fictional-workspace:ITEM");
    let fake = Fake::new(Ok((0, BRIEF, "")));
    let mut spec = launch(None);
    inject(&request, &gemini(), &mut spec, true, &fake);
    assert!(fake.calls.borrow().is_empty());
    assert!(!spec.prompt.unwrap().contains("fictional-workspace"));
}

#[test]
fn keyless_registry_defaults_only_to_plangraph() {
    for registry in [None, Some(r#"{"hosts":[]}"#)] {
        assert!(public_project("plangraph", registry));
        assert!(!public_project("private-fixture", registry));
    }
    assert!(!public_project("plangraph", Some(r#"{"public_repos":[]}"#)));
    let named = Some(r#"{"public_repos":["public-fixture"]}"#);
    assert!(public_project("public-fixture", named));
    assert!(!public_project("plangraph", named));
}
