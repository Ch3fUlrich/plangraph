//! Run the whole-workspace push gate without selecting or executing test commands.

use super::{step, Step};

/// The exact formatting, lint and document headroom commands required of the landing head.
pub(super) fn steps() -> Vec<Step> {
    use pg_worker_core::fast_check_stamp::landing_gate::COMMANDS;
    COMMANDS
        .iter()
        .map(|(label, argv)| step(label, argv))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lane planning contains only the three required gate commands.
    #[test]
    fn lane_gate_plan_starts_no_test_process() {
        let plan = steps();
        assert_eq!(plan.len(), 3);
        assert!(plan.iter().all(|step| !step.is_test()));
        assert_eq!(
            plan[0].args,
            [
                "cargo",
                "fmt",
                "--check",
                "--manifest-path",
                "rust/Cargo.toml"
            ]
        );
        assert!(plan[1]
            .args
            .windows(3)
            .any(|arg| arg == ["--workspace", "--all-targets", "--"]));
        assert!(plan[2].args.iter().any(|arg| arg == "--doc-headroom"));
    }
}
