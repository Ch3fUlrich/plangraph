//! The tab-separated rendering of a route-shadow report.
use super::Report;
use std::io::Write;

fn percent(rate: Option<f64>) -> String {
    rate.map_or_else(|| "—".into(), |rate| format!("{:.1}%", 100.0 * rate))
}

pub(super) fn write_text(out: &mut dyn Write, report: &Report<'_>) -> std::io::Result<()> {
    writeln!(out, "Since {} UTC | generated {} | sample floor {} | benchmarks {} | rows read {} | in window {} | dropped before since {} | dropped missing route {} | dropped pinned {} | dropped unclassified {} | verification unavailable for {} cards",
        report.since, report.generated_at.to_rfc3339(), report.sample_floor, report.bench_source,
        report.rows_read, report.input_n, report.excluded_before_since, report.excluded_missing_route,
        report.excluded_pinned, report.excluded_unclassified, report.verification_unavailable_cards)?;
    let [pinned, routed] = &report.groups[..] else {
        unreachable!("groups() returns the pinned and the routed group")
    };
    writeln!(out, "Pinned share {} ({} of {} routed attempts) | pinned failed {} ({} of {}) | route-chosen failed {} ({} of {})",
        percent(report.pinned_share), pinned.outcome.n, pinned.outcome.n + routed.outcome.n,
        percent(pinned.outcome.failure_rate), pinned.outcome.failed_n, pinned.outcome.n,
        percent(routed.outcome.failure_rate), routed.outcome.failed_n, routed.outcome.n)?;
    writeln!(out, "Task class\tRole\tN\tSample\tFixed leg\tFixed picks/scored\tFixed observed\tFixed first pass (n)\tFixed USD/verified (n)\tUtility leg\tUtility picks/scored\tUtility observed\tUtility first pass (n)\tUtility USD/verified (n)\tFully scored runs")?;
    if report.rows.is_empty() {
        writeln!(out, "No classified, unpinned attempts in this window.")?;
    }
    for row in &report.rows {
        let sample = if row.below_sample_floor {
            "below floor"
        } else {
            "at floor or above"
        };
        write!(out, "{}\t{}\t{}\t{sample}", row.task_class, row.role, row.n)?;
        for arm in [&row.fixed, &row.utility] {
            let ratio = percent(arm.first_pass_rate);
            let cost = arm
                .cost_per_verified_success_usd
                .map_or_else(|| "—".into(), |cost| format!("{cost:.3}"));
            write!(
                out,
                "\t{}\t{}/{}\t{}\t{ratio} ({})\t{cost} ({})",
                arm.leg.unwrap_or("—"),
                arm.picks,
                arm.decisions_n,
                arm.observed_n,
                arm.first_pass_n,
                arm.verified_n
            )?;
        }
        writeln!(out, "\t{}", row.utility_complete_n)?;
    }
    Ok(())
}
