use super::fix_key::fix_key;
use super::github::Github;
use super::main_freeze::{Diagnosis, Effects};
use super::main_freeze_gh::GhEffects;
use super::{load_tasks, Task};
use serde_json::Value;
use std::path::Path;

struct Recorded;

impl Github for Recorded {
    fn pages(&mut self, _: &str, _: Option<&str>) -> Result<Vec<Value>, String> {
        Err("unused".into())
    }
    fn page(&mut self, _: &str, _: Option<&str>) -> Result<Vec<Value>, String> {
        Err("unused".into())
    }
    fn log(&mut self, _: u64) -> Result<String, String> {
        Err("unused".into())
    }
    fn rerun(&mut self, _: u64) -> Result<(), String> {
        Err("unused".into())
    }
}

fn effects<'a>(gh: &'a mut Recorded, dir: &'a Path) -> impl Effects + 'a {
    GhEffects {
        gh,
        repo: "o/r".into(),
        dir,
        define: |_: &mut Task| Ok(true),
        close: |_: &str| Ok(()),
    }
}

fn diagnosis(test: &str) -> Diagnosis {
    Diagnosis {
        tests: vec![test.into()],
        incomplete: false,
    }
}

#[test]
fn main_fix_task_key_ignores_run_and_episode() {
    let dir = tempfile::tempdir().unwrap();
    let mut gh = Recorded;
    let fx = effects(&mut gh, dir.path());
    let d = diagnosis("same::test");
    assert_eq!(fx.fix_task_key(5, 0, &d), fx.fix_task_key(6, 0, &d));
    assert_eq!(fx.fix_task_key(5, 0, &d), fx.fix_task_key(5, 1, &d));
}

#[test]
fn different_tests_get_different_keys() {
    let dir = tempfile::tempdir().unwrap();
    let mut gh = Recorded;
    let fx = effects(&mut gh, dir.path());
    assert_ne!(
        fx.fix_task_key(5, 0, &diagnosis("a::test")),
        fx.fix_task_key(5, 0, &diagnosis("b::test"))
    );
}

#[test]
fn main_freeze_key_equals_the_scan_key_for_main() {
    let dir = tempfile::tempdir().unwrap();
    let mut gh = Recorded;
    let fx = effects(&mut gh, dir.path());
    assert_eq!(
        fix_key("o/r", "main", "t"),
        fx.fix_task_key(5, 0, &diagnosis("t"))
    );
}

#[test]
fn second_run_of_the_same_test_appends_a_sighting_and_keeps_one_row() {
    let dir = tempfile::tempdir().unwrap();
    let mut gh = Recorded;
    let mut fx = effects(&mut gh, dir.path());
    let d = diagnosis("t::broken");
    let first = fx.fix_task(5, 0, &d).unwrap();
    let second = fx.fix_task(6, 0, &d).unwrap();
    assert_eq!(first, second);
    let tasks = load_tasks(&dir.path().join("tasks.jsonl")).unwrap();
    assert_eq!(tasks.len(), 1);
    let row = &tasks[&first];
    assert_eq!(row.run_id, 6);
    let ids: Vec<u64> = row.sightings.iter().map(|s| s.run_id).collect();
    assert_eq!(ids, vec![5, 6]);
}

#[test]
fn a_third_sighting_of_the_same_run_is_not_duplicated() {
    let dir = tempfile::tempdir().unwrap();
    let mut gh = Recorded;
    let mut fx = effects(&mut gh, dir.path());
    let d = diagnosis("t::broken");
    let key = fx.fix_task(5, 0, &d).unwrap();
    fx.fix_task(6, 0, &d).unwrap();
    fx.fix_task(6, 0, &d).unwrap();
    let tasks = load_tasks(&dir.path().join("tasks.jsonl")).unwrap();
    let ids: Vec<u64> = tasks[&key].sightings.iter().map(|s| s.run_id).collect();
    assert_eq!(ids, vec![5, 6]);
}

#[test]
fn a_row_without_sightings_still_loads() {
    let line = r#"{"key":"plangraph:CI-FIX-1","head":"main","pr":null,"run_id":5,"job":"main","test":"t","excerpt":"x","priority":10,"keeper_defined":true,"keeper_key":"plangraph:CI-FIX-1","sha":null}"#;
    let task: Task = serde_json::from_str(line).unwrap();
    assert!(task.sightings.is_empty());
    assert_eq!(task.run_id, 5);
}
