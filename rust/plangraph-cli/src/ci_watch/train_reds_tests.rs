use super::*;

#[test]
fn reruns_on_one_train_do_not_promote_a_test_but_two_distinct_trains_do() {
    let test = "tests/test_ci_select_rust_inputs.py::test_repo_rust_inputs_are_classified";
    let mut observations = BTreeMap::new();
    note(&mut observations, 1, test);
    note(&mut observations, 1, test);
    assert!(promoted(&observations).is_empty());
    note(&mut observations, 2, test);
    assert_eq!(promoted(&observations), BTreeSet::from([test.to_owned()]));
}
