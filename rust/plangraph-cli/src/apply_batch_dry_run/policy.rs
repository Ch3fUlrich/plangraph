use super::input::{Batch, Options, PlanOp};
use super::preview;
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyString, PyTuple};
use std::path::Path;

type Refusals = Vec<(usize, String)>;

pub(super) struct Validated {
    pub batch: Batch,
    pub refusals: Refusals,
    pub preview: Option<preview::Report>,
}

pub(super) enum Validation {
    Batch(Validated),
    PinMismatch(String),
    UsageError(String),
}

/// Load the checked-out policy and validate the same serialized body the apply path sends.
pub(super) fn validate(checkout: &Path, options: &Options) -> Result<Validation, String> {
    Python::attach(|py| validate_in(py, checkout, options)).map_err(|error| error.to_string())
}

/// Share parsing and request encoding with the live apply path during the migration.
fn validate_in(py: Python<'_>, checkout: &Path, options: &Options) -> PyResult<Validation> {
    let path = py.import("sys")?.getattr("path")?.cast_into::<PyList>()?;
    path.insert(0, checkout.join("src").to_string_lossy().as_ref())?;
    path.insert(0, checkout.join("tools").to_string_lossy().as_ref())?;
    let live = py.import("apply_batch")?;
    let json = py.import("json")?;
    let transport = py.import("apply_batch_transport")?;
    let timeout = match transport.call_method1("timeout_seconds", (&options.timeout,)) {
        Ok(timeout) => timeout,
        Err(error) => return Ok(Validation::UsageError(message(py, error)?)),
    };
    let keeper = KeeperPolicy::load(py)?;
    let file = &options.batch_file;
    let batch = live
        .call_method1("load_batch", (file,))?
        .cast_into::<PyDict>()?;
    let base = batch
        .get_item("base_seq")?
        .unwrap_or_else(|| py.None().into_bound(py));
    if options.per_op && !base.is_none() {
        return Ok(Validation::UsageError(
            "base_seq needs the atomic mode (drop --per-op)".into(),
        ));
    }
    let ops = required(&batch, "ops")?.cast_into::<PyList>()?;
    if !(1..=ops.len()).contains(&options.from) {
        return Ok(Validation::UsageError(format!(
            "--from must be between 1 and {}",
            ops.len()
        )));
    }
    let source = live.call_method1("resolve_source", (file, required(&batch, "source")?))?;
    let digest = live.call_method1("sha256_of", (&source,))?;
    if !digest.eq(required(&batch, "source_sha256")?)? {
        return Ok(Validation::PinMismatch(source.extract()?));
    }
    let token = match live.call_method1("read_token", (&options.token_file,)) {
        Ok(token) => token,
        Err(error) => return Ok(Validation::UsageError(message(py, error)?)),
    };
    let mut refusals = Refusals::new();
    for (index, op) in (1..).zip(ops.iter()).skip(options.from - 1) {
        let checked = (|| {
            live.call_method1("validate_op", (&op,))?;
            keeper.check(op.cast::<PyDict>()?)?;
            let request = live
                .call_method1("build_request", (op, &source, &digest))?
                .cast_into::<PyTuple>()?;
            let wire = serialize(&json, &request.get_item(1)?)?;
            if options.per_op {
                keeper.check_body(wire.to_str()?.len())?;
            }
            Ok::<_, PyErr>(())
        })();
        if let Err(error) = checked {
            refusals.push((index, message(py, error)?));
        }
    }
    if refusals.is_empty() && !options.per_op {
        let body = py.import("apply_batch_atomic")?.call_method1(
            "payload",
            (
                &ops,
                options.from,
                &source,
                &digest,
                &base,
                false,
                required(&batch, "batch")?,
            ),
        )?;
        if let Err(error) = keeper.check_body(serialize(&json, &body)?.to_str()?.len()) {
            refusals.push((options.from, message(py, error)?));
        }
    }
    let plan_ops: Vec<_> = ops
        .iter()
        .map(|op| plan_op(&live, &op))
        .collect::<PyResult<_>>()?;
    let required_preview = options.preview
        || plan_ops[options.from - 1..]
            .iter()
            .any(|op| op.edits_criteria);
    let preview = if !refusals.is_empty() {
        None
    } else if required_preview && options.per_op {
        Some(preview::Report {
            code: 2,
            lines: vec!["error: criteria dry runs need the atomic mode (drop --per-op)".into()],
        })
    } else {
        let request = preview::Request {
            ops,
            source,
            digest,
            base_seq: base,
            label: required(&batch, "batch")?,
            principal: required(&batch, "principal")?,
            token,
        };
        preview::run(&live, request, options, &timeout, required_preview)?
    };
    Ok(Validation::Batch(Validated {
        batch: Batch { ops: plan_ops },
        refusals,
        preview,
    }))
}

/// Report operation names and keys through the shared batch display policy.
fn plan_op(live: &Bound<'_, PyModule>, op: &Bound<'_, PyAny>) -> PyResult<PlanOp> {
    let Ok(fields) = op.cast::<PyDict>() else {
        return Ok(PlanOp {
            verb: "?".into(),
            key: "-".into(),
            replaces_dependencies: false,
            edits_criteria: false,
        });
    };
    let verb = fields
        .get_item("op")?
        .and_then(|value| value.extract().ok())
        .unwrap_or_else(|| "?".into());
    let key = live
        .call_method1("op_key", (op,))?
        .extract()
        .unwrap_or_else(|_| "-".into());
    let mut replaces_dependencies = false;
    let mut edits_criteria = false;
    if verb == "edit" {
        if let Some(fields) = fields
            .get_item("fields")?
            .and_then(|value| value.cast_into::<PyDict>().ok())
        {
            replaces_dependencies = fields
                .get_item("depends_on")?
                .is_some_and(|value| value.is_instance_of::<PyList>());
            edits_criteria = fields.contains("done_criteria")?;
        }
    }
    Ok(PlanOp {
        verb,
        key,
        replaces_dependencies,
        edits_criteria,
    })
}

struct KeeperPolicy<'py> {
    tiers: Bound<'py, PyModule>,
    text: Bound<'py, PyAny>,
    create: Bound<'py, PyAny>,
    refused: Bound<'py, PyAny>,
    max_body: usize,
}

impl<'py> KeeperPolicy<'py> {
    /// Resolve Keeper methods and the API cap from the same checkout as the batch tool.
    fn load(py: Python<'py>) -> PyResult<Self> {
        Ok(Self {
            tiers: py.import("plangraph.keeper.store_tiers")?,
            text: py
                .import("plangraph.keeper.store_input")?
                .getattr("InputMixin")?,
            create: py
                .import("plangraph.keeper.store_create")?
                .getattr("CreateMixin")?,
            refused: py.import("plangraph.keeper.errors")?.getattr("Refused")?,
            max_body: py
                .import("plangraph.keeper.api")?
                .getattr("MAX_BODY")?
                .extract()?,
        })
    }

    /// Check all definitions in a create, or the supplied definition fields in an edit.
    fn check(&self, op: &Bound<'py, PyDict>) -> PyResult<()> {
        let name: String = required(op, "op")?.extract()?;
        match name.as_str() {
            "create" => {
                let item = required(op, "item")?;
                if let Ok(items) = item.cast::<PyList>() {
                    for entry in items.iter() {
                        self.check_create(entry.cast::<PyDict>()?)?;
                    }
                } else {
                    self.check_create(item.cast::<PyDict>()?)?;
                }
            }
            "edit" => {
                let fields = required(op, "fields")?.cast_into::<PyDict>()?;
                let key: String = required(op, "key")?.extract()?;
                self.check_fields(&fields, &key)?;
                self.text
                    .call_method1("_criteria_amendment_fields", (&fields, &key))?;
                if let Some(tier) = fields.get_item("review_tier")? {
                    self.check_tier(&fields, tier, false)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Apply the creation defaults before checking restrictions on the requested tier.
    fn check_create(&self, fields: &Bound<'py, PyDict>) -> PyResult<()> {
        let project: String = required(fields, "project")?.extract()?;
        let id: String = required(fields, "id")?.extract()?;
        let key = format!("{project}:{id}");
        self.check_fields(fields, &key)?;
        self.create.call_method1("_folded_note", (fields, &key))?;
        let tier = match fields
            .get_item("review_tier")?
            .filter(|tier| !tier.is_none())
        {
            Some(tier) => tier,
            None => self.tiers.call_method1(
                "default_review_tier",
                (
                    project,
                    id,
                    nullable(fields, "title")?,
                    nullable(fields, "track")?,
                ),
            )?,
        };
        self.check_tier(fields, tier, true)
    }

    /// Use Keeper's field cuts, credential guards and review-name policy.
    fn check_fields(&self, fields: &Bound<'py, PyDict>, key: &str) -> PyResult<()> {
        self.text.call_method1("_check_text", (fields, key))?;
        self.tiers
            .call_method1("check_named_review_model", (fields, key))?;
        Ok(())
    }

    /// Validate the stateless checks. An edit with omitted evidence needs Keeper's stored item.
    fn check_tier(
        &self,
        fields: &Bound<'py, PyDict>,
        tier: Bound<'py, PyAny>,
        create: bool,
    ) -> PyResult<()> {
        let tier = self.tiers.call_method1("validated_review_tier", (tier,))?;
        if create || fields.contains("evidence_kinds")? {
            self.tiers.call_method1(
                "validated_decision_tier",
                (&tier, nullable(fields, "evidence_kinds")?),
            )?;
        }
        self.tiers.call_method1(
            "check_seat_clause_tier",
            (nullable(fields, "done_criteria")?, tier),
        )?;
        Ok(())
    }

    /// Use the live JSON serialization and match the handler's size refusal.
    fn check_body(&self, bytes: usize) -> PyResult<()> {
        if bytes > self.max_body {
            return Err(PyErr::from_value(self.refused.call1((
                "too_large",
                format!("body exceeds {} bytes", self.max_body),
            ))?));
        }
        Ok(())
    }
}

/// Preserve Keeper's wording and Python batch-shape errors in the op report.
fn message(py: Python<'_>, error: PyErr) -> PyResult<String> {
    Ok(error.value(py).str()?.to_str()?.to_owned())
}

/// Encode the payload using the same strict JSON settings as the live transport.
fn serialize<'py>(
    json: &Bound<'py, PyModule>,
    body: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyString>> {
    let kwargs = PyDict::new(json.py());
    kwargs.set_item("allow_nan", false)?;
    Ok(json
        .call_method("dumps", (body,), Some(&kwargs))?
        .cast_into::<PyString>()?)
}

/// Read an optional JSON field as Python `None` when it was omitted.
fn nullable<'py>(object: &Bound<'py, PyDict>, field: &str) -> PyResult<Bound<'py, PyAny>> {
    Ok(object
        .get_item(field)?
        .unwrap_or_else(|| object.py().None().into_bound(object.py())))
}

/// Read a field that the shared loader or operation validator requires.
fn required<'py>(object: &Bound<'py, PyDict>, field: &str) -> PyResult<Bound<'py, PyAny>> {
    object
        .get_item(field)?
        .ok_or_else(|| PyValueError::new_err(format!("missing {field}")))
}
