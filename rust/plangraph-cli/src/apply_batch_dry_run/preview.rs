//! Route a dry-run transaction through the same authenticated Keeper transport as live apply.

use super::input::Options;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList};

pub(super) struct Request<'py> {
    pub ops: Bound<'py, PyList>,
    pub source: Bound<'py, PyAny>,
    pub digest: Bound<'py, PyAny>,
    pub base_seq: Bound<'py, PyAny>,
    pub label: Bound<'py, PyAny>,
    pub principal: Bound<'py, PyAny>,
    pub token: Bound<'py, PyAny>,
}

pub(super) struct Report {
    pub code: i32,
    pub lines: Vec<String>,
}

impl Report {
    /// Produce a refusal without an HTTP transaction.
    fn refuse(code: i32, message: String) -> Option<Self> {
        Some(Self {
            code,
            lines: vec![message],
        })
    }
}

/// Try a rolled-back transaction and distinguish unavailable transport from Keeper refusals.
pub(super) fn run<'py>(
    live: &Bound<'py, PyModule>,
    request: Request<'py>,
    options: &Options,
    timeout: &Bound<'py, PyAny>,
    required: bool,
) -> PyResult<Option<Report>> {
    let py = live.py();
    let session = live
        .getattr("Session")?
        .call1((&options.url, &request.token))?;
    let transport = py.import("apply_batch_transport")?;
    session.setattr("mutation_timeout", timeout)?;
    let mut lines = Vec::new();
    let lookup = session
        .call_method1("get", ("whoami",))
        .and_then(|identity| {
            let identity = identity.cast_into::<PyDict>()?;
            let name: String = identity.call_method1("get", ("name", ""))?.extract()?;
            let role: String = identity.call_method1("get", ("role", ""))?.extract()?;
            lines.push(format!("acting as {name} ({role})"));
            let granted = if role == "l1" {
                session
                    .call_method1("get", ("apply_grants",))?
                    .call_method1("get", ("grants",))?
                    .is_truthy()?
            } else {
                role == "router"
            };
            Ok((name, role, granted))
        });
    match lookup {
        Ok((name, role, granted)) => {
            let principal: String = request.principal.extract()?;
            if name != principal || !granted {
                return Ok(Report::refuse(1, format!("error: principal mismatch: batch wants {principal:?} (router or granted l1), token acts as {name:?} ({role})")));
            }
            if role == "l1" && options.per_op {
                return Ok(Report::refuse(
                    2,
                    "error: a granted l1 token needs the atomic mode (drop --per-op)".into(),
                ));
            }
        }
        Err(error) => {
            let identity_read = !lines.is_empty();
            let error = error.value(py);
            let code: String = error.getattr("code")?.extract()?;
            let msg: String = error.getattr("msg")?.extract()?;
            if !identity_read && code == "unreachable" && !required && !msg.contains("whoami reply")
            {
                return Ok(None);
            }
            let lookup = if identity_read {
                "apply grants lookup"
            } else {
                "whoami"
            };
            if !options.allow_no_whoami || options.per_op {
                return Ok(Report::refuse(
                    2,
                    format!("error: {lookup} failed: {code} {msg}"),
                ));
            }
            lines.push(format!(
                "warning: {lookup} failed ({code}) {msg}, continuing due to --allow-no-whoami"
            ));
        }
    }
    let atomic = py.import("apply_batch_atomic")?;
    let preview_body = atomic.call_method1(
        "payload",
        (
            &request.ops,
            options.from,
            &request.source,
            &request.digest,
            &request.base_seq,
            true,
            &request.label,
        ),
    )?;
    let submitted = format!("slice {}-{}", options.from, request.ops.len());
    let identity: String = transport
        .call_method1(
            "operation_identity",
            (
                &request.principal,
                "apply_ops",
                preview_body,
                &request.digest,
                &submitted,
            ),
        )?
        .extract()?;
    lines.push(format!(
        "operation {identity}; {submitted} (reconciliation fingerprint, not an idempotency key)"
    ));
    let errors = (live.getattr("ApiError")?, live.getattr("BatchError")?);
    let (code, reply): (i32, Vec<String>) = atomic
        .call_method1(
            "send",
            (
                session,
                request.ops,
                options.from,
                request.source,
                request.digest,
                errors,
                live.getattr("op_key")?,
                request.base_seq,
                true,
                request.label,
                identity,
                submitted,
            ),
        )?
        .extract()?;
    if code == 0 {
        lines.extend(reply);
    } else {
        // Queue-mode callers consume the first refusal as the actionable report line.
        lines.splice(0..0, reply);
    }
    Ok(Some(Report { code, lines }))
}
