use super::*;

#[test]
fn native_writer_collects_a_committed_head_on_success_and_failure() {
    for (result, expected_exit) in [(Ok(0), 0), (Err((7, "failed after commit".into())), 7)] {
        let mut driver = Fake {
            head_script: vec!["writer"],
            ..Default::default()
        };
        let record = finish(
            &mut driver,
            json!({"admitted_base_sha": "base", "final_head": "writer"}),
            result,
        );
        assert_eq!(record["exit_code"], expected_exit);
        assert_eq!(driver.alpha_heads, ["writer"]);
        assert_eq!(record["alpha"]["writer"], "writer");
    }
}
