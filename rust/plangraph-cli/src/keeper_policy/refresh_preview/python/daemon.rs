//! Bind the native merge endpoint after the original Keeper server is ready.
use super::{
    batch::{invoke, method},
    Object, Python, Raw, Result,
};
use serde::Serialize;
use serde_json::{json, Value};

static READY: super::MethodDef = method(c"native_merge_ready", ready);
static CONTROL: super::MethodDef = method(c"native_merge_control", control);
static RECORD_FAILURE: super::MethodDef = method(c"native_merge_scan_failure", record_scan_failure);

impl Python {
    pub(in super::super) fn json<T: Serialize>(&self, value: &T) -> Result<Object<'_>> {
        let data =
            serde_json::to_string(value).map_err(|err| format!("encode Keeper exchange: {err}"))?;
        self.module("json")?.method("loads", &[&self.text(&data)?])
    }

    pub(in super::super) fn daemon_ready(&self, settings: &Object<'_>) -> Result<Object<'_>> {
        self.scoped_callable(&READY, settings)
    }

    /// Save the caught scan exception before Keeper publishes the failed generation.
    pub(in super::super) fn capture_scan_failures(
        &self,
        refresh: &Object<'_>,
    ) -> Result<Object<'_>> {
        let failure = self.dict()?;
        refresh.set(
            "_record_scan_failure",
            &self.scoped_callable(&RECORD_FAILURE, &failure)?,
        )?;
        Ok(failure)
    }

    /// Return details for this generation. A failed build without an exception exceeded its budget.
    pub(in super::super) fn scan_failure(
        &self,
        refresh: &Object<'_>,
        failure: &Object<'_>,
    ) -> Result<Value> {
        let generation = refresh.attr("_generation")?.decode_json::<u64>()?;
        let recorded = failure.method("get", &[&self.text("current")?])?;
        let recorded = recorded
            .decode_json::<Option<(u64, Value)>>()?
            .filter(|(seen, _)| *seen == generation)
            .map(|(_, reply)| reply);
        let limit = refresh.attr("SCAN_BUDGET_SECONDS")?;
        let limit = self.module("builtins")?.method("str", &[&limit])?;
        let seconds = self
            .decode(&limit)?
            .parse::<f64>()
            .ok()
            .filter(|limit| limit.is_finite());
        let mut reply = recorded.unwrap_or_else(|| {
            json!({
                "scan": "failed", "error": "budget_exceeded", "step": "scan", "seconds": seconds,
                "reason": "merge index refresh exceeded its scan budget",
            })
        });
        reply["generation"] = json!(generation);
        reply["budget_seconds"] = json!(seconds);
        Ok(reply)
    }

    /// Run native I/O without holding the interpreter lock or touching Python objects.
    pub(in super::super) fn native<T>(&self, work: impl FnOnce() -> T) -> T {
        struct Restore<'a>(&'a super::Api, Raw);
        impl Drop for Restore<'_> {
            fn drop(&mut self) {
                unsafe { (self.0.restore_gil)(self.1) };
            }
        }
        let _restore = Restore(&self.0, unsafe { (self.0.release_gil)() });
        work()
    }

    /// Enter a Keeper lock or I/O context and always leave it before reporting a Rust error.
    pub(in super::super) fn with<'py, T>(
        &'py self,
        manager: &Object<'py>,
        work: impl FnOnce(Object<'py>) -> Result<T>,
    ) -> Result<T> {
        let none = self.module("builtins")?.attr("None")?;
        let view = manager.method("__enter__", &[])?;
        let result = work(view);
        manager.method("__exit__", &[&none, &none, &none])?;
        result
    }
}

/// Install native processing after the authenticated Keeper server is ready.
unsafe extern "C" fn ready(settings: Raw, args: Raw) -> Raw {
    invoke(settings, args, |py, settings, args| {
        let server = args.tuple_at(0)?;
        let refresh = server.attr("merge_refresh")?;
        let original = refresh.attr("control")?;
        let failure = py.capture_scan_failures(&refresh)?;
        // The background start/resume builder must batch cold deployment reads
        // just as the scoped builder does, before it reaches the next default ref.
        let read = refresh.attr("_read_candidates")?;
        refresh.set("_read_candidates", &py.batch_snapshot(&read)?)?;
        let data = py.arguments(&[&server, &settings, &original, &failure])?;
        refresh.set("control", &py.scoped_callable(&CONTROL, &data)?)?;
        Ok(Some(py.module("builtins")?.attr("None")?))
    })
}

/// Preserve the legacy control verbs and enrich a failed status with the builder's reason.
unsafe extern "C" fn control(data: Raw, args: Raw) -> Raw {
    invoke(data, args, |py, data, args| {
        let action = args.tuple_at(0)?;
        let verb = action.decode_json::<Value>()?;
        if verb.is_object() {
            return super::super::daemon::control(
                py,
                &data.tuple_at(0)?,
                &data.tuple_at(1)?,
                &action,
            )
            .map(Some);
        }
        let reply = data
            .tuple_at(2)?
            .call_preserving_error(&[&action], || Ok(()))?;
        if let Some(reply) = &reply {
            if reply.decode_json::<Value>()?["scan"] == "failed" {
                let refresh = data.tuple_at(0)?.attr("merge_refresh")?;
                return py
                    .json(&py.scan_failure(&refresh, &data.tuple_at(3)?)?)
                    .map(Some);
            }
        }
        Ok(reply)
    })
}

/// Return None to the Python builder so its failed scan publishes no index.
unsafe extern "C" fn record_scan_failure(failure: Raw, args: Raw) -> Raw {
    invoke(failure, args, |py, failure, args| {
        if let Err(error) = save_scan_failure(py, &failure, &args) {
            eprintln!("keeper: cannot record merge scan failure: {error}");
        }
        Ok(Some(py.module("builtins")?.attr("None")?))
    })
}

/// Report expected refusals and a path-free source location for unexpected exceptions.
fn save_scan_failure(py: &Python, failure: &Object<'_>, args: &Object<'_>) -> Result<()> {
    let generation = args.tuple_at(0)?.decode_json::<u64>()?;
    let started = args.tuple_at(1)?.decode_json::<f64>()?;
    let exception = args.tuple_at(2)?;
    let errors = py.module("plangraph.keeper.errors")?;
    let site = py.decode(&errors.method("failure_site", &[&exception])?)?;
    let refused = py
        .module("builtins")?
        .method("isinstance", &[&exception, &errors.attr("Refused")?])?
        .truth()?;
    let (error, reason) = if refused {
        let error = py.decode(&exception.attr("code")?)?;
        let reason = py.decode(&exception.attr("msg")?)?;
        (error, pg_worker_core::redact::redact(&reason))
    } else {
        ("scan_error".into(), site.clone())
    };
    let now = py
        .module("plangraph.keeper.api_routes")?
        .method("monotonic", &[])?
        .decode_json::<f64>()?;
    let reply = json!({"scan": "failed", "error": error, "reason": reason, "step": site,
                       "seconds": (now - started).max(0.0)});
    failure.method(
        "__setitem__",
        &[&py.text("current")?, &py.json(&(generation, reply))?],
    )?;
    Ok(())
}
