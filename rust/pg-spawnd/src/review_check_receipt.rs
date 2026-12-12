//! Require an exact nextest result for a review with an explicit Rust test selection.

use crate::{errors::ToolError, placement::parameter};
use quick_xml::{events::Event, Reader};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    fs,
    io::Read,
    path::Path,
    process::Command,
    time::{Duration, Instant},
};

const REPORT_LIMIT: usize = 1024 * 1024;
const COMMAND_LIMIT: Duration = Duration::from_secs(900);

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ExpectedTest {
    package: String,
    binary_id: String,
    test_name: String,
}

impl ExpectedTest {
    /// Read and validate one request tuple without interpreting it as command syntax.
    fn parse(value: &Value) -> Result<Self, &'static str> {
        let test: Self =
            serde_json::from_value(value.clone()).map_err(|_| "invalid_expectation")?;
        let valid = |value: &str| {
            !value.trim().is_empty() && value.len() <= 512 && !value.chars().any(char::is_control)
        };
        if !valid(&test.binary_id)
            || !valid(&test.test_name)
            || !valid(&test.package)
            || !test
                .package
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err("invalid_expectation");
        }
        Ok(test)
    }

    /// Restrict both commands to literal names in all three components of the tuple.
    fn filter(&self) -> String {
        fn literal(value: &str) -> String {
            let mut escaped = String::new();
            for ch in value.chars() {
                if ch.is_whitespace() {
                    use std::fmt::Write;
                    let _ = write!(escaped, "\\u{{{:x}}}", u32::from(ch));
                    continue;
                }
                if matches!(ch, '\\' | '/' | ')' | ',') {
                    escaped.push('\\');
                }
                escaped.push(ch);
            }
            escaped
        }
        format!(
            "package(={}) & binary_id(={}) & test(={})",
            literal(&self.package),
            literal(&self.binary_id),
            literal(&self.test_name),
        )
    }
}

/// Resolve the requested test and refuse any retry that changes or drops an earlier tuple.
pub(crate) fn selection(
    requested: Option<&Value>,
    previous: Option<&Value>,
) -> Result<Option<ExpectedTest>, &'static str> {
    let requested = requested.map(ExpectedTest::parse).transpose()?;
    if let Some(previous) = previous {
        if requested.as_ref() != Some(&ExpectedTest::parse(previous)?) {
            return Err("changed_expectation");
        }
    }
    Ok(requested)
}

/// Carry the admission-owned checkout and, on retry, the original request and head.
pub(crate) struct Attempt<'a> {
    pub(crate) requested: Option<&'a Value>,
    pub(crate) previous: Option<&'a Value>,
    pub(crate) head: Option<&'a str>,
    pub(crate) checkout: Option<&'a Path>,
    pub(crate) dry_run: bool,
}

impl Attempt<'_> {
    /// Return a fresh witness to add to the run record before the harness starts.
    pub(crate) fn admit(self) -> Result<Option<Value>, ToolError> {
        self.check()
            .map_err(|reason| parameter(format!("review_check_receipt_refused: {reason}")))
    }

    /// Validate the request and run the selected test only in the clean detached checkout.
    fn check(self) -> Result<Option<Value>, &'static str> {
        let previous_test = self
            .previous
            .and_then(|record| record.get("review_expected_test"));
        if self.previous.is_some() && previous_test.is_none() && self.requested.is_some() {
            return Err("changed_expectation");
        }
        let Some(expected) = selection(self.requested, previous_test)? else {
            return Ok(None);
        };
        if self.dry_run {
            return Ok(None);
        }
        let head = self.head.ok_or("missing_head")?;
        if self
            .previous
            .is_some_and(|record| record["head_sha"].as_str() != Some(head))
        {
            return Err("changed_head");
        }
        let checkout = self.checkout.ok_or("missing_isolated_checkout")?;
        let verify = || {
            pg_worker_core::seat_pool::verify_review_head(checkout, head)
                .map_err(|_| "checkout_head_mismatch")
        };
        verify()?;
        let evidence = tempfile::Builder::new()
            .prefix("plangraph-review-test-")
            .tempdir()
            .map_err(|_| "attempt_storage_unavailable")?;
        // Keep the report private to this attempt while retaining the host's Cargo target.
        let store = evidence.path().join("nextest");
        let store_path = store.to_str().ok_or("attempt_storage_unavailable")?;
        let store_config = evidence.path().join("nextest.toml");
        fs::write(
            &store_config,
            format!("[store]\ndir = {}\n", json!(store_path)),
        )
        .map_err(|_| "attempt_storage_unavailable")?;
        let tool_config = format!("plangraph-review:{}", store_config.display());
        let report = store.join("ci/junit.xml");
        let witness = observe(&expected, head, &report, |run| {
            verify()?;
            nextest(checkout, &tool_config, &expected, run)
        })?;
        verify()?;
        Ok(Some(witness))
    }
}

/// Run a bounded nextest command and return the inventory or the selected run's exit status.
fn nextest(
    checkout: &Path,
    tool_config: &str,
    expected: &ExpectedTest,
    run: bool,
) -> Result<Vec<u8>, &'static str> {
    let phase = if run { "run" } else { "list" };
    let failure = if run { "run_failed" } else { "list_failed" };
    let mut command = Command::new("cargo");
    command
        .current_dir(checkout.join("rust"))
        .args([
            "nextest",
            phase,
            "--locked",
            "--manifest-path",
            "Cargo.toml",
        ])
        .args(["--config-file", ".config/nextest.toml", "--profile", "ci"])
        .args(["--tool-config-file", tool_config])
        .args(["-p", &expected.package, "-E", &expected.filter()]);
    if run {
        command.args(["--no-tests=fail", "--retries", "0"]);
    } else {
        command.args(["--message-format", "json"]);
    }
    let output =
        pg_worker_core::host_command::capture(&mut command, COMMAND_LIMIT).map_err(|_| failure)?;
    if !output.status.success() {
        return Err(failure);
    }
    Ok(output.stdout)
}

/// Check the inventory and require a fresh, matching JUnit testcase before issuing a receipt.
pub(crate) fn observe(
    expected: &ExpectedTest,
    head: &str,
    report: &Path,
    mut command: impl FnMut(bool) -> Result<Vec<u8>, &'static str>,
) -> Result<Value, &'static str> {
    require_absent(report)?;
    let started = Instant::now();
    let inventory = command(false)?;
    verify_inventory(expected, &inventory)?;
    let list_ms = started.elapsed().as_millis() as u64;
    require_absent(report)?;

    let started = Instant::now();
    command(true)?;
    let run_ms = started.elapsed().as_millis() as u64;
    verify_report(expected, report)?;
    Ok(json!({
        "head_sha":head, "package":expected.package, "binary_id":expected.binary_id,
        "test_name":expected.test_name, "test_count":1, "list_ms":list_ms, "run_ms":run_ms,
    }))
}

/// Error on any pre-existing report entry, including a symlink or unreadable path.
fn require_absent(path: &Path) -> Result<(), &'static str> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        _ => Err("stale_report"),
    }
}

/// The requested identity must be the only matching inventory row, and it must be runnable.
fn verify_inventory(expected: &ExpectedTest, raw: &[u8]) -> Result<(), &'static str> {
    let inventory: Value = serde_json::from_slice(raw).map_err(|_| "invalid_inventory")?;
    let suites = inventory["rust-suites"]
        .as_object()
        .ok_or("invalid_inventory")?;
    let mut matches = suites.values().filter_map(|suite| {
        if suite["package-name"] != expected.package
            || suite["binary-id"] != expected.binary_id
            || suite["status"] != "listed"
        {
            return None;
        }
        suite["testcases"].get(&expected.test_name)
    });
    let test = matches.next().ok_or("no_match")?;
    if matches.next().is_some() {
        return Err("ambiguous_selection");
    }
    if test["ignored"] == true {
        return Err("ignored_test");
    }
    if test["ignored"] != false || test["filter-match"]["status"] != "matches" {
        return Err("no_match");
    }
    Ok(())
}

/// Parse a bounded nextest JUnit report, with XML document type processing disabled.
fn verify_report(expected: &ExpectedTest, path: &Path) -> Result<(), &'static str> {
    let status = fs::symlink_metadata(path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            "missing_report"
        } else {
            "invalid_report"
        }
    })?;
    if !status.is_file() || status.len() > REPORT_LIMIT as u64 {
        return Err("invalid_report");
    }
    let mut text = String::new();
    crate::records::open_record(path)
        .and_then(|file| file.take(REPORT_LIMIT as u64 + 1).read_to_string(&mut text))
        .map_err(|_| "invalid_report")?;
    if text.len() > REPORT_LIMIT {
        return Err("invalid_report");
    }
    verify_xml(expected, &text)
}

/// Require one passing testcase at the expected suite and reject every additional case.
fn verify_xml(expected: &ExpectedTest, text: &str) -> Result<(), &'static str> {
    let invalid = "invalid_report";
    let mismatch = "report_selection_mismatch";
    let mut reader = Reader::from_str(text);
    reader.config_mut().expand_empty_elements = true;
    let mut depth = 0usize;
    let mut root_seen = false;
    let mut matching_suite = false;
    let mut case_open = false;
    let mut case_seen = false;
    loop {
        match reader.read_event().map_err(|_| invalid)? {
            Event::DocType(_) => return Err(invalid),
            Event::Start(tag) => {
                depth += 1;
                let mut name = None;
                let mut classname = None;
                for attr in tag.attributes() {
                    let attr = attr.map_err(|_| invalid)?;
                    let value = attr
                        .decode_and_unescape_value(reader.decoder())
                        .map_err(|_| invalid)?;
                    match attr.key.as_ref() {
                        b"name" => name = Some(value),
                        b"classname" => classname = Some(value),
                        _ => {}
                    }
                }
                match (depth, tag.name().as_ref()) {
                    (1, b"testsuites") if !root_seen => root_seen = true,
                    (1, _) => return Err(invalid),
                    (2, b"testsuite") => {
                        matching_suite = name.as_deref() == Some(&expected.binary_id);
                    }
                    (3, b"testcase")
                        if matching_suite
                            && !case_seen
                            && classname.as_deref() == Some(&expected.binary_id)
                            && name.as_deref() == Some(&expected.test_name) =>
                    {
                        case_seen = true;
                        case_open = true;
                    }
                    (_, b"testcase") => return Err(mismatch),
                    (4, b"system-out" | b"system-err") if case_open => {}
                    (_, _) if case_open => return Err(mismatch),
                    _ => {}
                }
            }
            Event::End(_) => {
                if depth == 3 {
                    case_open = false;
                }
                if depth == 2 {
                    matching_suite = false;
                }
                depth = depth.checked_sub(1).ok_or(invalid)?;
            }
            Event::Text(value) if depth == 0 && !value.trim_ascii().is_empty() => {
                return Err(invalid);
            }
            Event::CData(_) | Event::GeneralRef(_) if depth == 0 => return Err(invalid),
            Event::Eof => {
                return if depth != 0 || !root_seen {
                    Err(invalid)
                } else if !case_seen {
                    Err(mismatch)
                } else {
                    Ok(())
                };
            }
            _ => {}
        }
    }
}
