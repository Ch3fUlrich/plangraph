//! Under the kill switch (`feeder.off`) a tick that cannot gather its facts still refuses with
//! `kill_switch` and exits 0: the hold is the decision, so an unreadable input must not fail the unit.
use serde_json::{json, Value};

pub(super) fn refusal(detail: String) -> (Value, i32) {
    let row = json!({"decision":"refused","reason":"kill_switch","refusals":["kill_switch"],"detail":detail});
    (row, 0)
}

#[cfg(test)]
mod tests {
    use super::super::runtime::run;
    use std::fs;

    fn tick(off: bool) -> i32 {
        let home = tempfile::tempdir().unwrap();
        if off {
            fs::create_dir_all(home.path().join(".config/plangraph")).unwrap();
            fs::write(home.path().join(".config/plangraph/feeder.off"), "").unwrap();
        }
        let policy = home.path().join("missing-policy.toml");
        let args = [
            "--once",
            "--dry-run",
            "--policy",
            policy.to_str().unwrap(),
            "--repo",
            "/",
        ];
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        run(home.path(), &Default::default(), &args)
    }

    #[test]
    fn a_failed_fact_read_under_the_kill_switch_is_a_healthy_refusal() {
        assert_eq!(tick(true), 0);
    }

    #[test]
    fn a_failed_fact_read_without_the_kill_switch_still_fails_the_unit() {
        assert_eq!(tick(false), 2);
    }
}
