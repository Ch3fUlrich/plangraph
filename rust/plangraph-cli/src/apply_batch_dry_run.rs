//! Read-only batch validation against the checked-out Keeper rules.

mod checkout;
mod input;
mod policy;
mod preview;

use std::collections::BTreeMap;

/// Check the selected operations and print a plan only if every check passes.
pub fn run(args: &[String]) -> i32 {
    let mut checkout_lines = Vec::new();
    let mut report = Vec::new();
    let queue = input::queue_attempt(args);
    let outcome = input::Options::parse(args)
        .map_err(|error| (2, error))
        .and_then(|options| validate(&options, &mut checkout_lines, &mut report));
    let code = match outcome {
        Ok(code) => code,
        Err((code, error)) => {
            eprintln!("error: {error}");
            if queue {
                report.insert(0, format!("error: {error}"));
            }
            code
        }
    };
    if queue && code != 0 {
        report.append(&mut checkout_lines);
        checkout_lines = report;
    } else {
        checkout_lines.append(&mut report);
    }
    for line in checkout_lines {
        println!("{line}");
    }
    code
}

/// Collect per-operation refusals before reporting any successful plan entries.
fn validate(
    options: &input::Options,
    checkout_lines: &mut Vec<String>,
    report: &mut Vec<String>,
) -> Result<i32, (i32, String)> {
    let error = |error| (1, error);
    let checkout = options.checkout().map_err(error)?;
    if !checkout::report(&checkout, options.allow_stale, checkout_lines).map_err(error)? {
        report.push("error: batch tool checkout is behind origin/main".into());
        return Ok(4);
    }
    let result = match policy::validate(&checkout, options).map_err(error)? {
        policy::Validation::Batch(result) => result,
        policy::Validation::PinMismatch(source) => {
            report.push(format!(
                "source {source}: sha256 mismatch (refusing before any call)"
            ));
            return Ok(1);
        }
        policy::Validation::UsageError(message) => {
            return Err((2, message));
        }
    };
    let batch = result.batch;
    let refusals = result.refusals;
    let selected = batch.selected(options.from).map_err(error)?;
    if let Some((first, _)) = refusals.first() {
        for (index, message) in &refusals {
            let op = &batch.ops[*index - 1];
            report.push(format!(
                "op {index} {} {}: error {message}",
                op.verb, op.key
            ));
        }
        report.push(format!("resume with --from {first}"));
        report.push(format!(
            "refused {} of {} entries; nothing applied",
            refusals.len(),
            selected.len()
        ));
        return Ok(1);
    }
    if let Some(preview) = result.preview {
        report.extend(preview.lines);
        if preview.code != 0 {
            return Ok(preview.code);
        }
        plan(
            selected,
            options.from,
            "checked on Keeper",
            options.per_op,
            report,
        );
        report.push("preview: nothing applied (dry run on the keeper)".into());
    } else {
        plan(
            selected,
            options.from,
            "no calls made",
            options.per_op,
            report,
        );
    }
    Ok(0)
}

/// Report the exact slice and flag dependency-list replacement explicitly.
fn plan(
    ops: &[input::PlanOp],
    start: usize,
    outcome: &str,
    per_op: bool,
    report: &mut Vec<String>,
) {
    if !per_op && ops.len() > 100 {
        report.push(format!("warning: {} operations may exceed the proxy deadline; use ordered, dependency-closed batches of at most 100 operations", ops.len()));
    }
    let mut counts = BTreeMap::new();
    for (index, op) in (start..).zip(ops) {
        let verb = &op.verb;
        let key = &op.key;
        report.push(format!("plan {index} {verb} {key}"));
        if op.replaces_dependencies {
            report.push(format!("note {index} edit {key}: depends_on list REPLACES the whole list (use {{add: [...], remove: [...]}} to keep others)"));
        }
        *counts.entry(verb).or_insert(0) += 1;
    }
    let counts = counts
        .into_iter()
        .map(|(verb, count)| format!("{verb} {count}"))
        .collect::<Vec<_>>();
    report.push(format!("dry run: {} ({outcome})", counts.join(", ")));
}
