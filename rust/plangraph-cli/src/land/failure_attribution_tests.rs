use super::*;
use crate::land::build_tests::{g, part, Fx};
use serde_json::{json, Value};

struct Forge {
    row: Value,
    jobs_read: bool,
}

impl Github for Forge {
    fn value(&mut self, endpoint: &str) -> Result<Value, String> {
        assert_eq!(endpoint, "actions/runs/7/attempts/2");
        Ok(self.row.clone())
    }

    fn pages(&mut self, endpoint: &str, field: Option<&str>) -> Result<Vec<Value>, String> {
        assert_eq!(endpoint, "actions/runs/7/attempts/2/jobs?per_page=100");
        assert_eq!(field, Some("jobs"));
        self.jobs_read = true;
        Ok(vec![
            json!({"id": 40, "name": "pytest", "conclusion": "failure"}),
            json!({"id": 41, "name": "ci-gate", "conclusion": "failure"}),
        ])
    }

    fn page(&mut self, _: &str, _: Option<&str>) -> Result<Vec<Value>, String> {
        unreachable!("only an exact attempt is queried")
    }

    fn log(&mut self, job: u64) -> Result<String, String> {
        assert_eq!(job, 40);
        Ok("FAILED test_case.py::test_first - AssertionError".into())
    }

    fn rerun(&mut self, _: u64) -> Result<(), String> {
        unreachable!("attribution is read-only")
    }
}

#[test]
fn reads_failed_jobs_only_for_the_red_attempt_on_the_frozen_head() {
    let repo = Fx::new();
    let head = repo.commit(&repo.base(), "test_case.py", "pass\n");
    let manifest = build::build(&repo.input(vec![part(1, &head, None)], "", None))
        .unwrap()
        .manifest
        .unwrap();
    let row = json!({
        "id": 7, "run_attempt": 2, "head_sha": manifest.train_sha,
        "path": super::super::go_verify::WORKFLOW_PATH, "status": "completed", "conclusion": "failure"
    });
    for (field, value) in [
        ("run_attempt", json!(1)),
        ("head_sha", json!(head)),
        ("conclusion", json!("success")),
        ("path", json!(".github/workflows/unrelated.yml")),
    ] {
        let mut forge = Forge {
            row: row.clone(),
            jobs_read: false,
        };
        forge.row[field] = value;
        assert!(attempt_tests(&mut forge, &manifest, 7, 2).is_err());
        assert!(!forge.jobs_read);
    }
    let mut forge = Forge {
        row,
        jobs_read: false,
    };
    let tests = attempt_tests(&mut forge, &manifest, 7, 2).unwrap();
    assert_eq!(tests, BTreeSet::from(["test_case.py::test_first".into()]));
}

#[test]
fn red_train_attributes_only_an_exclusive_test_and_omits_its_stack() {
    let fx = Fx::new();
    let base = fx.base();
    let root = fx.commit(&base, "test_root.py", "root\n");
    let root = fx.commit(&root, "test_shared.py", "root\n");
    let child = fx.commit(&root, "test_child.py", "child\n");
    let child = fx.commit(&child, "test_shared.py", "child\n");
    let independent = fx.commit(&base, "test_other.py", "other\n");
    let parts = vec![
        part(1, &root, None),
        part(2, &child, Some((1, &root))),
        part(3, &independent, None),
    ];
    let mut manifest = build::build(&fx.input(parts, "", None))
        .unwrap()
        .manifest
        .unwrap();
    let retained = manifest.parts.iter_mut().find(|part| part.pr == 3).unwrap();
    retained.own_base = Some(base.clone());
    let attribute = |ids: &[&str]| {
        let tests = ids.iter().map(|id| id.to_string()).collect::<BTreeSet<_>>();
        attribute(fx.path(), &manifest, &tests, &BTreeMap::new()).unwrap()
    };
    let (dropped, rest) = attribute(&["test_root.py::test_a"]).unwrap();
    assert_eq!(dropped, BTreeSet::from([1, 2]));
    assert_eq!(rest.iter().map(|part| part.pr).collect::<Vec<_>>(), [3]);
    assert_eq!(rest[0].own_base.as_deref(), Some(base.as_str()));
    assert!(attribute(&["test_unknown.py::test_a"]).is_none());
    assert!(attribute(&["test_shared.py::test_a"]).is_none());
    let (dropped, remaining) =
        attribute(&["test_root.py::test_a", "test_other.py::test_b"]).unwrap();
    assert_eq!(dropped, BTreeSet::from([1, 2, 3]));
    assert!(remaining.is_empty());
}

#[test]
fn red_train_can_isolate_two_independent_bad_batches() {
    let fx = Fx::new();
    std::fs::create_dir_all(fx.path().join("rust/worker-core/tests")).unwrap();
    std::fs::write(
        fx.path().join("rust/Cargo.toml"),
        "[workspace]\nmembers = ['worker-core']\n",
    )
    .unwrap();
    std::fs::write(
        fx.path().join("rust/worker-core/Cargo.toml"),
        "[package]\nname = 'pg-worker-core'\n",
    )
    .unwrap();
    g(fx.path(), &["add", "rust"]);
    g(fx.path(), &["commit", "-qm", "fixture workspace manifests"]);
    let base = fx.base();
    let parts = [
        "test_left.py",
        "rust/worker-core/tests/right.rs",
        "test_good.py",
    ]
    .into_iter()
    .enumerate()
    .map(|(index, file)| part(index as u64 + 1, &fx.commit(&base, file, "pass\n"), None))
    .collect();
    let manifest = build::build(&fx.input(parts, "", None))
        .unwrap()
        .manifest
        .unwrap();
    std::fs::write(
        fx.path().join("rust/worker-core/Cargo.toml"),
        "[package]\nname = 'renamed-after-build'\n",
    )
    .unwrap();
    g(fx.path(), &["add", "rust"]);
    g(
        fx.path(),
        &[
            "commit",
            "-qm",
            "advance the checkout after freezing the train",
        ],
    );
    let tests = BTreeSet::from([
        "test_left.py::test_a".into(),
        "pg-worker-core::right test_b".into(),
    ]);
    let (dropped, remaining) = attribute(fx.path(), &manifest, &tests, &BTreeMap::new())
        .unwrap()
        .unwrap();
    assert_eq!(dropped, BTreeSet::from([1, 2]));
    assert_eq!(
        remaining.iter().map(|part| part.pr).collect::<Vec<_>>(),
        [3]
    );
}

#[test]
fn exact_part_ci_can_attribute_an_unchanged_test_but_conflicts_are_ambiguous() {
    let fx = Fx::new();
    let base = fx.base();
    let left = fx.commit(&base, "left.txt", "left\n");
    let right = fx.commit(&base, "test_right.py", "right\n");
    let parts = vec![part(1, &left, None), part(2, &right, None)];
    let manifest = build::build(&fx.input(parts, "", None))
        .unwrap()
        .manifest
        .unwrap();
    let unchanged = "test_existing.py::test_regression".to_owned();
    let right_test = "test_right.py::test_regression".to_owned();
    let evidence = BTreeMap::from([
        (unchanged.clone(), BTreeSet::from([1])),
        (right_test.clone(), BTreeSet::from([1])),
    ]);
    let attribute_one =
        |test| attribute(fx.path(), &manifest, &BTreeSet::from([test]), &evidence).unwrap();
    let (owner, remaining) = attribute_one(unchanged).unwrap();
    assert_eq!(owner, BTreeSet::from([1]));
    assert_eq!(
        remaining.iter().map(|part| part.pr).collect::<Vec<_>>(),
        [2]
    );
    assert!(attribute_one(right_test).is_none());
}
