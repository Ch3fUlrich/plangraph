use super::fix_key::{fix_key, task_output};
use super::github::Github;
use super::main_freeze::{Diagnosis, Effects};
use super::main_freeze_gh::GhEffects;
use super::{load_tasks, Task};
use crate::land::main_state::{Answer, State};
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
        close: |_: &str| Ok(true),
    }
}

fn diagnosis(test: &str) -> Diagnosis {
    Diagnosis {
        tests: vec![test.into()],
        incomplete: false,
        ..Diagnosis::default()
    }
}

#[test]
fn main_fix_task_key_ignores_run_and_separates_closed_episodes() {
    let dir = tempfile::tempdir().unwrap();
    let mut gh = Recorded;
    let fx = effects(&mut gh, dir.path());
    let d = diagnosis("same::test");
    let first = fx.fix_task_key(5, 0, &d).unwrap();
    assert_eq!(first, fx.fix_task_key(6, 0, &d).unwrap());
    assert_eq!(fx.fix_task_key(5, 1, &d).unwrap(), format!("{first}-e1"));
}

#[test]
fn different_tests_get_different_keys() {
    let dir = tempfile::tempdir().unwrap();
    let mut gh = Recorded;
    let fx = effects(&mut gh, dir.path());
    assert_ne!(
        fx.fix_task_key(5, 0, &diagnosis("a::test")).unwrap(),
        fx.fix_task_key(5, 0, &diagnosis("b::test")).unwrap()
    );
}

#[test]
fn main_freeze_key_equals_the_scan_key_for_main() {
    let dir = tempfile::tempdir().unwrap();
    let mut gh = Recorded;
    let fx = effects(&mut gh, dir.path());
    assert_eq!(
        fix_key("o/r", "main", "t"),
        fx.fix_task_key(5, 0, &diagnosis("t")).unwrap()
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

/// Green main retires a fix recorded by the scan before freeze had to file one itself.
#[test]
fn green_main_closes_a_scan_only_fix() {
    let dir = tempfile::tempdir().unwrap();
    let mut gh = Recorded;
    let mut closed = Vec::new();
    let mut fx = GhEffects {
        gh: &mut gh,
        repo: "o/r".into(),
        dir: dir.path(),
        define: |task: &mut Task| {
            task.keeper_key = Some(format!("{}-R5", task.key));
            Ok(true)
        },
        close: |key: &str| {
            closed.push(key.to_owned());
            Ok(true)
        },
    };
    let key = fx.fix_task(5, 0, &diagnosis("t::broken")).unwrap();
    let path = dir.path().join("tasks.jsonl");
    let mut other = load_tasks(&path).unwrap()[&key].clone();
    other.key = fix_key("other/repo", "main", &other.test);
    super::update_tasks(&path, |rows| {
        rows.insert(other.key.clone(), other.clone());
    })
    .unwrap();
    let answer = Answer {
        tip: "new-head".into(),
        state: State::Green,
        runs: vec![],
        bound_t: 1800,
        at: 100,
    };
    super::main_freeze_gh::pass(dir.path(), &answer, &Default::default(), &mut fx, 100).unwrap();
    assert_eq!(closed, [format!("{key}-R5")]);
    let remaining = load_tasks(&path).unwrap();
    assert_eq!(remaining.into_keys().collect::<Vec<_>>(), [other.key]);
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

#[test]
fn sightings_keep_only_the_newest_twenty_runs() {
    let dir = tempfile::tempdir().unwrap();
    let mut gh = Recorded;
    let mut fx = effects(&mut gh, dir.path());
    let d = diagnosis("t::broken");
    let mut key = String::new();
    for run in 1..=25 {
        key = fx.fix_task(run, 0, &d).unwrap();
    }
    let tasks = load_tasks(&dir.path().join("tasks.jsonl")).unwrap();
    let row = &tasks[&key];
    let ids: Vec<u64> = row.sightings.iter().map(|s| s.run_id).collect();
    assert_eq!(ids, (6..=25).collect::<Vec<u64>>());
    assert_eq!(row.run_id, 25);
}

#[test]
fn task_output_reports_sighting_only_for_a_new_run_on_an_existing_key() {
    let make = |run_id| Task {
        key: "plangraph:CI-FIX-1".into(),
        head: "main".into(),
        pr: None,
        run_id,
        job: "main".into(),
        test: "t::broken".into(),
        excerpt: "x".into(),
        priority: 10,
        keeper_defined: false,
        keeper_key: None,
        sha: None,
        sightings: vec![],
    };
    let old = make(5);
    let same = make(5);
    let next = make(6);
    assert!(task_output(&same, None, false)
        .unwrap()
        .starts_with("task: "));
    assert!(task_output(&same, None, true)
        .unwrap()
        .starts_with("would upsert task: "));
    assert!(task_output(&same, Some(&old), false)
        .unwrap()
        .starts_with("task: "));
    assert_eq!(
        task_output(&next, Some(&old), false).unwrap(),
        "sighting: plangraph:CI-FIX-1 run 6"
    );
}
