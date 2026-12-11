#![cfg(target_os = "linux")]

#[path = "support/fast_check_slot.rs"]
mod fixture;

use fixture::{command_output, git, sha256, write, Fixture, PACKAGES};
use pg_worker_core::{
    cargo_build_target::Placement,
    cargo_pool::LockWaitSample,
    disk_runtime, fast_check_stamp as receipt,
    worktree::{fast_check_stamp, fast_check_state_dir},
};
use regex::Regex;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const LABELS: &[&str] = &[
    "rust-test-env",
    "scrub",
    "file-size",
    "new-code-lang",
    "changelog-docs",
    "commit-gate",
    "diff-check",
    "jail-helper",
    "rust/fmt",
    "rust/clippy",
    "rust/test",
];
const CARGO_LABELS: &[&str] = &["jail-helper", "rust/fmt", "rust/clippy", "rust/test"];
type Reasons = BTreeMap<String, BTreeSet<String>>;

#[test]
#[ignore = "X0 requires coordinator admission and a fresh private run directory on the admitted volume"]
fn measure_checkout_reuse() {
    let scratch = fixture::directory("PG_X0_SCRATCH");
    let target = fixture::directory("CARGO_TARGET_DIR");
    let evidence = PathBuf::from(env::var_os("PG_X0_EVIDENCE").expect("set PG_X0_EVIDENCE"));
    let parent = evidence.parent().unwrap().canonicalize().unwrap();
    assert!(target.starts_with(&scratch) && parent.starts_with(&scratch));
    assert_eq!(
        fs::metadata(&target).unwrap().dev(),
        fs::metadata(&parent).unwrap().dev()
    );
    let evidence = parent.join(evidence.file_name().unwrap());
    fs::DirBuilder::new().mode(0o700).create(&evidence).unwrap();

    let experiment = std::panic::catch_unwind(|| measure(&target, &evidence));
    let result = match &experiment {
        Ok(decision) => json!({"status": "valid", "decision": decision, "rows": 4}),
        Err(error) => {
            let reason = error
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| error.downcast_ref::<&str>().copied())
                .unwrap_or("measurement panicked");
            json!({"status": "invalid", "reason": reason, "repeat": "all four samples"})
        }
    };
    save_json(&evidence.join("result.json"), &result);
    println!("{result}");
    if let Err(error) = experiment {
        std::panic::resume_unwind(error);
    }
}

fn measure(target: &Path, evidence: &Path) -> &'static str {
    let admission =
        env::var("PG_X0_ADMISSION").expect("record volume backing, limits and competing workload");
    assert!(!admission.trim().is_empty());
    let cli = Path::new(env!("CARGO_BIN_EXE_plangraph"))
        .canonicalize()
        .unwrap();
    assert!(cli.starts_with(target), "use the admitted Cargo target");
    let scratch = tempfile::Builder::new()
        .prefix("x0-")
        .tempdir_in(target)
        .unwrap();
    let fixture = Fixture::new(scratch.path(), cli);
    let toolchain = fixture.toolchain();
    let disposable = fixture.arm("disposable");
    let stable = fixture.arm("stable");
    let trees = disposable.trees();
    assert_eq!(trees, stable.trees());

    let status = fs::read_to_string("/proc/self/status").unwrap();
    let limits = fs::read_to_string("/proc/self/limits").unwrap();
    let space = disk_runtime::disk_space(scratch.path()).unwrap();
    save_json(
        &evidence.join("manifest.json"),
        &json!({
            "experiment": "X0", "design": "prospective", "expected_rows": 4,
            "started_utc": chrono::Utc::now().to_rfc3339(), "admission": admission,
            "source_revision": env::var("PG_X0_SOURCE_REVISION").expect("record the exact source base"),
            "harness_sha256": sha256(include_bytes!("fast_check_slot_reuse.rs")),
            "fixture_sha256": sha256(include_bytes!("support/fast_check_slot.rs")),
            "cli_sha256": sha256(&fs::read(&fixture.cli).unwrap()),
            "toolchain": toolchain, "trees_base_a_b": trees,
            "free_bytes": space.free, "total_bytes": space.total,
            "loadavg": fs::read_to_string("/proc/loadavg").unwrap().trim(),
            "cpu_affinity": status.lines().find(|line| line.starts_with("Cpus_allowed_list:")).unwrap(),
            "limits": limits, "check_labels": LABELS, "cargo_jobs": 1,
            "evidence_is_valid_only_if": "result.json reports valid with four rows",
        }),
    );

    sample(&fixture, &disposable, false, "A", &disposable.a, evidence);
    std::thread::sleep(Duration::from_secs(1)); // Separate the two source mtime epochs.
    git(&disposable.repo, &["checkout", "--detach", &disposable.b]);
    let disposable_b = sample(&fixture, &disposable, false, "B", &disposable.b, evidence);

    std::thread::sleep(Duration::from_secs(1));
    sample(&fixture, &stable, true, "A", &stable.a, evidence);
    let control = stable.source.join("rust/reuse-control/src/lib.rs");
    let identity = source_identity(&control);
    std::thread::sleep(Duration::from_secs(1));
    let stable_b = sample(&fixture, &stable, true, "B", &stable.b, evidence);
    assert_eq!(
        source_identity(&control),
        identity,
        "control source changed"
    );
    save_json(
        &evidence.join("stable-control.json"),
        &json!({
            "device": identity.0, "inode": identity.1, "mtime_seconds": identity.2,
            "mtime_nanoseconds": identity.3, "sha256": identity.4,
        }),
    );

    let expected = BTreeSet::from([String::from("reuse-leaf"), String::from("reuse-user")]);
    let stable_set: BTreeSet<_> = stable_b.into_keys().collect();
    let disposable_set: BTreeSet<_> = disposable_b.into_keys().collect();
    if stable_set == expected
        && stable_set.is_subset(&disposable_set)
        && stable_set != disposable_set
    {
        "keep D2"
    } else {
        "drop D2"
    }
}

fn sample(
    fixture: &Fixture,
    arm: &fixture::Arm,
    stable: bool,
    label: &str,
    head: &str,
    evidence: &Path,
) -> Reasons {
    let name = format!("{}-{label}", arm.name);
    let trace = format!("{name}.stderr");
    let stdout_file = format!("{name}.stdout");
    let cwd = if stable { &arm.source } else { &arm.repo };
    let mut command = fixture.command(&arm.repo, &fixture.cli);
    command
        .current_dir(cwd)
        .args(["fast-checks", "--base", &arm.base])
        .env("PLANGRAPH_CARGO_TARGET_DIR", &arm.primary)
        .env("PLANGRAPH_STATE_DIR", &arm.state);
    if !stable {
        command.arg("--owned-worktree");
    }
    let registrations = git(&arm.repo, &["worktree", "list", "--porcelain"]);
    let before = write_bytes();
    let start = Instant::now();
    if stable && label == "A" {
        let path = cwd.to_str().unwrap();
        git(
            &arm.repo,
            &["worktree", "add", "--detach", "--", path, head],
        );
    } else if stable {
        git(cwd, &["checkout", "--detach", head]);
    }
    let output = command.output().unwrap();
    let wall = start.elapsed();
    let after = write_bytes();

    // The measured process tree writes to pipes. Persist the original bytes only after sampling.
    let digest = sha256(&output.stderr);
    write(&evidence.join(&trace), &output.stderr);
    write(
        &evidence.join(format!("{trace}.sha256")),
        format!("{digest}\n"),
    );
    write(&evidence.join(&stdout_file), &output.stdout);
    let bytes = after
        .checked_sub(before)
        .expect("write_bytes moved backwards");
    let stdout = command_output(&output);
    let stderr = std::str::from_utf8(&output.stderr).unwrap();
    for flag in ["rust=true", "full=true"] {
        assert!(stdout.lines().any(|line| line == flag), "{name}: {flag}");
    }
    let labels: Vec<_> = stdout
        .lines()
        .filter_map(|line| line.split_once(" wall seconds: "))
        .map(|(label, _)| label)
        .filter(|label| *label != "fast-checks total")
        .collect();
    assert_eq!(labels, LABELS, "{name}");
    assert!(
        stdout
            .lines()
            .any(|line| line == "test independent_control_ran ... ok"),
        "{name}"
    );
    let control = format!(
        r"(?m)^ *Running `{}/debug/(?:[^/
`]+/)*reuse_control-[^/
`]+`$",
        regex::escape(arm.primary.to_str().unwrap()),
    );
    assert!(
        Regex::new(&control).unwrap().is_match(stderr),
        "{name}: wrong control executable"
    );
    let probe: Value = serde_json::from_str(
        stdout
            .lines()
            .find_map(|line| line.strip_prefix("X0 "))
            .unwrap(),
    )
    .unwrap();
    let checked = PathBuf::from(probe["cwd"].as_str().unwrap());
    assert_eq!(probe["head"], head);
    assert_eq!(probe["target"], json!(arm.primary));
    assert_eq!(probe["build_dir"], json!(arm.primary));
    assert_eq!(probe["pin"], json!(Placement::legacy(arm.primary.clone())));
    assert_eq!(
        probe["incremental"],
        pg_worker_core::rust_build::RustBuild::current().incremental_flag()
    );
    assert_eq!(probe["wrappers"], json!({}));
    let stamps = fast_check_state_dir(&arm.repo).unwrap();
    assert!(stamps.starts_with(arm.repo.join(".git")));
    let stamp = fast_check_stamp(&arm.repo, head).unwrap();
    let reference = receipt::local_receipt_ref(head);
    let receipt_file = if stable {
        assert_eq!(&checked, cwd);
        assert_eq!(git(cwd, &["rev-parse", "HEAD"]), head);
        assert!(!stamp.exists());
        assert!(git(&arm.repo, &["for-each-ref", &reference]).is_empty());
        None
    } else {
        assert_eq!(git(cwd, &["rev-parse", "HEAD"]), head);
        assert_eq!(checked.parent(), Some(stamps.as_path()));
        assert!(checked.to_str().unwrap().ends_with("-fast"));
        assert!(!checked.exists());
        assert_eq!(
            git(cwd, &["worktree", "list", "--porcelain"]),
            registrations
        );
        let blob = git(cwd, &["hash-object", stamp.to_str().unwrap()]);
        let noted = git(cwd, &["rev-parse", &format!("{reference}:{head}")]);
        assert_eq!(noted, blob);
        let stamp = fs::read_to_string(&stamp).unwrap();
        assert!(receipt::text_is_green(&stamp, head));
        assert_eq!(git(cwd, &["rev-list", "--count", &reference]), "1");
        let succeeded: Vec<_> = stamp
            .lines()
            .filter_map(|line| line.strip_prefix("check ")?.split_whitespace().next())
            .collect();
        assert_eq!(succeeded, LABELS);
        let file = format!("{name}.receipt");
        write(&evidence.join(&file), stamp);
        Some(file)
    };

    let telemetry = fs::read_to_string(arm.state.join("cargo-pool-lock-waits.jsonl")).unwrap();
    let from = if label == "A" { 0 } else { CARGO_LABELS.len() };
    let records: Vec<LockWaitSample> = telemetry
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(records.len(), from + CARGO_LABELS.len());
    for row in &records[from..] {
        assert_eq!(row.slot, 0);
        assert_eq!(row.run_id, format!("fast-checks {}", &head[..12]));
    }

    let (dirty, cold) = fingerprints(stderr, &arm.primary);
    if label == "A" {
        assert_eq!(
            cold.keys().map(String::as_str).collect::<BTreeSet<_>>(),
            PACKAGES.into_iter().collect::<BTreeSet<_>>()
        );
    }
    let row = json!({
        "arm": arm.name, "sample": label, "head": head, "base": arm.base,
        "wall_seconds": wall.as_secs_f64(), "write_bytes": bytes,
        "write_bytes_before": before, "write_bytes_after": after,
        "trace": trace, "trace_sha256": digest, "trace_bytes": output.stderr.len(),
        "stdout": stdout_file, "checkout_probe": probe, "slot": 0,
        "receipt": receipt_file, "check_labels": labels, "cargo_labels": CARGO_LABELS,
        "control_test": "independent_control_ran", "lease_events": &records[from..],
        "dirty_count": dirty.len(), "dirty": dirty, "cold_count": cold.len(), "cold": cold,
        "ended_utc": chrono::Utc::now().to_rfc3339(),
    });
    save_json(&evidence.join(format!("{name}.json")), &row);
    println!("{row}");
    dirty
}

fn fingerprints(stderr: &str, target: &Path) -> (Reasons, Reasons) {
    const LOG: &str = "cargo::compiler::fingerprint:";
    let events = Regex::new(concat!(
        r"(?m)^[^\n]*cargo::compiler::fingerprint: +fingerprint (dirty|error) for ([^\n]+)\n",
        r"(?:[^\n]*cargo::compiler::fingerprint: +(?:dirty|err): ([^\n]+))?",
        r"((?:\n\n?Caused by:\n[ \t]+[^\n]*)?)",
    ))
    .unwrap();
    let packages = Regex::new(r"\b(pg-jail|reuse-leaf|reuse-user|reuse-control)\b").unwrap();
    let target = target.to_str().unwrap();
    assert!(
        stderr.lines().any(|line| line.contains(LOG)
            && line.contains("fingerprint at:")
            && line.contains(target)),
        "missing leased-target trace"
    );
    let mut dirty = Reasons::new();
    let mut cold = Reasons::new();
    let mut changed_units = BTreeSet::new();
    let mut errors = Vec::new();
    for event in events.captures_iter(stderr) {
        let unit = event.get(2).unwrap().as_str();
        let name = packages
            .find(unit)
            .unwrap_or_else(|| panic!("unknown Cargo unit: {unit}"));
        let reason = event
            .get(3)
            .unwrap_or_else(|| panic!("missing fingerprint reason: {unit}"));
        let detail = format!("{unit}: {}{}", reason.as_str(), &event[4]);
        if &event[1] == "dirty" {
            changed_units.insert(unit);
            dirty
                .entry(name.as_str().into())
                .or_default()
                .insert(detail);
        } else if reason.as_str().contains("failed to read")
            && detail.contains("(os error 2)")
            && detail.contains(target)
            && detail.contains("/fingerprint/")
        {
            cold.entry(name.as_str().into()).or_default().insert(detail);
        } else {
            errors.push((unit, detail));
        }
    }

    // Cargo logs a comparison failure as an error too. A missing fingerprint
    // on that path has its own reason and never contributes to the D1 set.
    for (unit, detail) in errors {
        assert!(
            changed_units.contains(unit),
            "unclassified fingerprint error: {detail}"
        );
    }
    (dirty, cold)
}

fn source_identity(path: &Path) -> (u64, u64, i64, i64, String) {
    let meta = fs::metadata(path).unwrap();
    (
        meta.dev(),
        meta.ino(),
        meta.mtime(),
        meta.mtime_nsec(),
        sha256(&fs::read(path).unwrap()),
    )
}

fn write_bytes() -> u64 {
    fs::read_to_string("/proc/self/io")
        .unwrap()
        .lines()
        .find_map(|line| line.strip_prefix("write_bytes: "))
        .expect("missing Linux process write_bytes")
        .parse()
        .expect("invalid Linux process write_bytes")
}

fn save_json(path: &Path, value: &Value) {
    write(path, serde_json::to_vec_pretty(value).unwrap());
}
