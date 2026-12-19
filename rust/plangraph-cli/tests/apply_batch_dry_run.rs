#![cfg(unix)]

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    path::Path,
    process::{Command, Output},
};

mod apply_batch_support;
#[path = "../../test_support/python.rs"]
mod test_python;

/// Submit a batch without contacting a Keeper and collect its command report.
fn dry_run(ops: Vec<Value>, wrapper: Option<&str>, extra: &[&str]) -> Output {
    run_prepared(ops, wrapper, extra, |_| {})
}

/// Install the real compatibility script and allow a test to arrange conflicting inputs.
fn run_prepared(
    ops: Vec<Value>,
    wrapper: Option<&str>,
    extra: &[&str],
    prepare: impl FnOnce(&Path),
) -> Output {
    let fixture = tempfile::tempdir().unwrap();
    apply_batch_support::git(fixture.path(), &["init", "-b", "main"]);
    apply_batch_support::git(
        fixture.path(),
        &["commit", "--allow-empty", "-m", "fixture"],
    );
    apply_batch_support::attach_policy(fixture.path());
    let source = b"synthetic batch source\n";
    fs::write(fixture.path().join("source.txt"), source).unwrap();
    fs::write(fixture.path().join("token"), "fixture\n").unwrap();
    let batch = json!({
        "batch": "fixture", "principal": "router", "source": "source.txt",
        "source_sha256": format!("{:x}", Sha256::digest(source)), "ops": ops,
    });
    fs::write(fixture.path().join("batch.yaml"), batch.to_string()).unwrap();
    prepare(fixture.path());
    let binary = Path::new(env!("CARGO_BIN_EXE_plangraph"));
    let mut command = if let Some(dry_flag) = wrapper {
        let mut python = test_python::command();
        let path = env::var_os("PATH").unwrap_or_default();
        let path = env::join_paths(
            std::iter::once(binary.parent().unwrap().to_path_buf()).chain(env::split_paths(&path)),
        )
        .unwrap();
        let shadow = fixture.path().join("shadow/plangraph");
        fs::create_dir_all(&shadow).unwrap();
        fs::write(shadow.join("__init__.py"), "").unwrap();
        python
            .arg(fixture.path().join("tools/apply_batch.py"))
            .arg(dry_flag)
            .env("PATH", path)
            .env("PYTHONPATH", shadow.parent().unwrap())
            .current_dir(fixture.path());
        python
    } else {
        let mut native = Command::new(binary);
        native
            .args(["apply-batch-dry-run", "--checkout"])
            .arg(fixture.path());
        native
    };
    if extra.contains(&"--") {
        command.current_dir(fixture.path());
    } else {
        command.arg(fixture.path().join("batch.yaml"));
    }
    command
        .args(["--url", "http://127.0.0.1:0", "--token-file"])
        .arg(fixture.path().join("token"))
        .args(extra)
        .output()
        .unwrap()
}

/// Only a large atomic batch is exposed to the single-call proxy deadline.
#[test]
fn proxy_deadline_warning_is_for_atomic_batches_only() {
    for (flags, warning) in [(&[][..], true), (&["--per-op"][..], false)] {
        let ops = (1..=101).map(|n| create(n, json!({}))).collect();
        let output = dry_run(ops, None, flags);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).contains("may exceed the proxy deadline"),
            warning
        );
    }
}

#[test]
/// The offline port retains Keeper's named-review, credential and tier guards.
fn dry_run_keeps_existing_definition_guards() {
    let credential_shape = ["password demo/", "example123"].concat();
    let output = dry_run(
        vec![
            create(1, json!({"description": "Require review by gpt-6.2-sol."})),
            create(2, json!({"note": credential_shape})),
            create(
                3,
                json!({"done_criteria": "Two seats pass.", "review_tier": "none", "evidence_kinds": ["decision"]}),
            ),
            create(4, json!({"review_tier": "invalid fixture tier"})),
        ],
        None,
        &[],
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    for (op, message) in [
        (1, "names"),
        (2, "credential"),
        (3, "review_tier is 'none'"),
        (4, "review_tier must be one of"),
    ] {
        assert!(
            stdout
                .lines()
                .any(|line| line.starts_with(&format!("op {op} ")) && line.contains(message)),
            "{output:?}"
        );
    }
    let output = dry_run(vec![create(1, json!({}))], None, &[]);
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("no calls made"));
}

/// Assign the given definition fields to the numbered create operation.
fn create(index: usize, fields: Value) -> Value {
    let mut item = json!({"project": "plangraph", "id": format!("FIXTURE-{index}"), "title": "Synthetic fixture"});
    item.as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    json!({"op": "create", "item": item})
}

#[test]
/// Dry run refuses the same definition limits and tiers as Keeper, with original op numbers.
fn dry_run_reports_keeper_definition_refusals() {
    let output = dry_run(
        vec![
            create(1, json!({"description": "x".repeat(2001)})),
            create(2, json!({"done_criteria": "x".repeat(601)})),
            create(
                3,
                json!({"review_tier": "standard", "evidence_kinds": ["decision"]}),
            ),
            create(
                4,
                json!({"review_tier": "standard", "done_criteria": "Accept by two families."}),
            ),
        ],
        None,
        &[],
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    for (op, message) in [
        (1, "description exceeds 2000 characters"),
        (2, "done_criteria exceeds 600 characters"),
        (3, "decision-only evidence requires review_tier='none'"),
        (4, "two seats/families need review_tier 'high'"),
    ] {
        assert!(
            stdout
                .lines()
                .any(|line| line.starts_with(&format!("op {op} ")) && line.contains(message)),
            "{output:?}"
        );
    }
}

#[test]
/// Body size is checked on the submitted request and a batch under every cap passes.
fn dry_run_reports_keeper_body_limit() {
    let output = dry_run(
        (1..550)
            .map(|i| create(i, json!({"description": "x".repeat(2000)})))
            .collect(),
        None,
        &[],
    );
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("op 1 ") && stdout.contains("body exceeds 1048576 bytes"),
        "{output:?}"
    );
    let output = dry_run(
        vec![create(
            1,
            json!({"description": "x".repeat(2000), "done_criteria": "x".repeat(600)}),
        )],
        None,
        &[],
    );
    assert!(output.status.success(), "{output:?}");
}

#[test]
/// An offline plan preserves operation indexes, dependency replacement and size advice.
fn offline_plan_describes_dependency_replacement_and_size() {
    let mut ops = vec![
        json!({"op": "edit", "key": "plangraph:FIXTURE", "fields": {"depends_on": ["plangraph:DEPENDENCY"]}}),
    ];
    ops.extend(
        (0..100).map(|index| json!({"op": "cancel", "key": format!("plangraph:FIXTURE-{index}")})),
    );
    let output = dry_run(ops, None, &[]);
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("plan 1 edit plangraph:FIXTURE"));
    assert!(stdout.contains(
        "depends_on list REPLACES the whole list (use {add: [...], remove: [...]} to keep others)"
    ));
    assert!(
        stdout.contains("101 operations")
            && stdout.contains("dependency-closed batches of at most 100")
    );
    assert!(stdout.contains("dry run: cancel 100, edit 1 (no calls made)"));
}

/// The compatibility script routes abbreviated dry runs through the same queue-safe planner.
#[test]
fn legacy_batch_dry_run_abbreviation_reports_the_refusal_first() {
    let fixture = tempfile::tempdir().unwrap();
    let queue = fixture.path().join("pending");
    let output = dry_run(
        vec![json!({"op":"edit","key":"invalid","fields":{"title":"Fixture"}})],
        Some("--dry"),
        &[
            "--queue-line",
            "fixture entry",
            "--queue-file",
            queue.to_str().unwrap(),
        ],
    );
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stdout).starts_with("op 1 edit invalid: error"),
        "{output:?}"
    );
    assert!(!queue.exists());
}

/// Both usage errors take precedence over a mismatched source pin and missing token.
#[test]
fn batch_usage_errors_precede_pin_and_token_checks() {
    for (args, expected) in [
        (&["--from", "2"][..], "--from must be between 1 and 1"),
        (&["--per-op"][..], "base_seq needs the atomic mode"),
    ] {
        let output = run_prepared(vec![create(1, json!({}))], None, args, |root| {
            let path = root.join("batch.yaml");
            let mut batch: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            batch["base_seq"] = json!(1);
            batch["source_sha256"] = json!("0".repeat(64));
            fs::write(path, batch.to_string()).unwrap();
            fs::remove_file(root.join("token")).unwrap();
        });
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains(expected));
    }
}

/// The wrapper preserves separator paths and honors an explicit checkout before them.
#[test]
fn batch_wrapper_keeps_separator_and_explicit_checkout() {
    let operations = vec![create(1, json!({}))];
    let output = run_prepared(
        operations.clone(),
        Some("--dry"),
        &["--", "-batch"],
        |root| {
            fs::rename(root.join("batch.yaml"), root.join("-batch")).unwrap();
        },
    );
    assert!(output.status.success(), "{output:?}");
    let foreign = tempfile::tempdir().unwrap();
    let output = run_prepared(
        operations,
        Some("--dry"),
        &[
            "--checkout",
            foreign.path().to_str().unwrap(),
            "--",
            "-batch",
        ],
        |root| {
            fs::rename(root.join("batch.yaml"), root.join("-batch")).unwrap();
        },
    );
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("Keeper checkout unavailable"));
}
