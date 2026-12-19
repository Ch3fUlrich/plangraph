//! Attach native observation preparation to a private Keeper scan.
use super::{cstr, MethodDef, Object, Python, Raw, Result, CALLBACK_API};
use std::{marker::PhantomData, ptr};

static SNAPSHOT: MethodDef = method(c"native_refresh_snapshot", snapshot);
static WARM: MethodDef = method(c"native_refresh_warm", warm);
static LOOKUP: MethodDef = method(c"native_refresh_lookup", lookup);

pub(super) const fn method(name: &'static std::ffi::CStr, call: super::CFunction) -> MethodDef {
    MethodDef {
        name: name.as_ptr(),
        call,
        flags: 0x0001,
        doc: ptr::null(),
    }
}

impl Python {
    /// Wrap the committed read without taking an extra store read or changing its transaction.
    pub(in super::super) fn batch_snapshot(&self, original: &Object<'_>) -> Result<Object<'_>> {
        self.scoped_callable(&SNAPSHOT, original)
    }

    /// Overlay exact observations, keeping the original callable for cache misses.
    pub(in super::super) fn batch_lookup<'py>(
        &'py self,
        original: &Object<'py>,
        values: &Object<'py>,
    ) -> Result<Object<'py>> {
        let payload = self.arguments(&[original, values])?;
        self.scoped_callable(&LOOKUP, &payload)
    }
}

impl<'py> Object<'py> {
    /// Leave a Python exception set for the native callback's caller after restoring its adapter.
    pub(in super::super) fn call_preserving_error(
        &self,
        args: &[&Self],
        cleanup: impl FnOnce() -> Result<()>,
    ) -> Result<Option<Self>> {
        let py = self.python;
        let args = py.arguments(args)?;
        let value = unsafe { (py.0.call)(self.value, args.value, ptr::null_mut()) };
        if value.is_null() {
            let (mut kind, mut error, mut trace) =
                (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
            unsafe { (py.0.fetch_error)(&mut kind, &mut error, &mut trace) };
            let _ = cleanup();
            unsafe { (py.0.restore_error)(kind, error, trace) };
            return Ok(None);
        }
        let value = py.object(value, "native batch return")?;
        cleanup()?;
        Ok(Some(value))
    }
}

/// Attach batching only to the detached scan, leaving the live store's adapters alone.
unsafe extern "C" fn snapshot(original: Raw, _: Raw) -> Raw {
    invoke(original, ptr::null_mut(), |py, original, _| {
        let Some(read) = original.call_preserving_error(&[], || Ok(()))? else {
            return Ok(None);
        };
        // The legacy projects control also reads candidates, outside any generation.
        if !py
            .module("plangraph.keeper.timing")?
            .method("merge_refresh_timing", &[])?
            .truth()?
        {
            return Ok(Some(read));
        }
        let scan = read.tuple_at(1)?;
        isolate_adapters(py, &scan)?;
        let warm = scan.attr("_warm_merge_candidates")?;
        let payload = py.arguments(&[&scan, &warm])?;
        scan.set(
            "_warm_merge_candidates",
            &py.scoped_callable(&WARM, &payload)?,
        )?;
        Ok(Some(read))
    })
}

/// Keep repository warming adapters private so concurrent daemon readers use their normal caches.
fn isolate_adapters<'py>(py: &'py Python, scan: &Object<'py>) -> Result<()> {
    let builtins = py.module("builtins")?;
    let none = builtins.attr("None")?;
    let ctx = builtins.method("getattr", &[scan, &py.text("ctx")?, &none])?;
    if !ctx.truth()? {
        return Ok(());
    }
    let copy = py.module("copy")?.attr("copy")?;
    let ctx = copy.call(&[&ctx], &[])?;
    let mapping = builtins
        .method("isinstance", &[&ctx, &builtins.attr("dict")?])?
        .truth()?;
    for name in ["git", "ci"] {
        let key = py.text(name)?;
        let adapter = scan.method("_adapter", &[&key])?;
        if !adapter.truth()? {
            continue;
        }
        if name == "git" {
            let fields = builtins.method("getattr", &[&adapter, &py.text("__dict__")?, &none])?;
            if fields.value != none.value {
                // Share the normal work index across generations, including the first cold read.
                fields.method(
                    "setdefault",
                    &[&py.text("_context_work_index")?, &py.dict()?],
                )?;
            }
        }
        let adapter = copy.call(&[&adapter], &[])?;
        if name == "git"
            && builtins
                .method("hasattr", &[&adapter, &py.text("_context_pure_git")?])?
                .truth()?
        {
            adapter.delete("_context_pure_git")?;
        }
        if mapping {
            ctx.method("__setitem__", &[&key, &adapter])?;
        } else {
            ctx.set(name, &adapter)?;
        }
    }
    scan.set("ctx", &ctx)
}

unsafe extern "C" fn warm(payload: Raw, args: Raw) -> Raw {
    invoke(payload, args, |py, payload, args| {
        super::super::observations::warm(py, &payload.tuple_at(0)?, &payload.tuple_at(1)?, &args)
    })
}

unsafe extern "C" fn lookup(payload: Raw, args: Raw) -> Raw {
    let Some(api) = CALLBACK_API.get() else {
        return ptr::null_mut();
    };
    // CPython supplies the actual positional tuple, which is also the lookup key.
    let values = unsafe { (api.tuple_item)(payload, 1) };
    let value = unsafe { (api.dict_item)(values, args) };
    if !value.is_null() {
        unsafe { (api.incref)(value) };
        return value;
    }
    if !unsafe { (api.error_set)() }.is_null() {
        return ptr::null_mut();
    }
    let original = unsafe { (api.tuple_item)(payload, 0) };
    unsafe { (api.call)(original, args, ptr::null_mut()) }
}

pub(super) fn invoke<F>(payload: Raw, args: Raw, call: F) -> Raw
where
    F: for<'py> FnOnce(&'py Python, Object<'py>, Object<'py>) -> Result<Option<Object<'py>>>,
{
    let Some(api) = CALLBACK_API.get() else {
        return ptr::null_mut();
    };
    let py = Python(*api, PhantomData);
    let result = (|| {
        // CPython holds both objects and the GIL throughout the callback.
        unsafe { (api.incref)(payload) };
        let payload = py.object(payload, "native batch payload")?;
        let args = if args.is_null() {
            py.arguments(&[])?
        } else {
            unsafe { (api.incref)(args) };
            py.object(args, "native batch arguments")?
        };
        call(&py, payload, args)
    })();
    match result {
        Ok(Some(value)) => {
            unsafe { (api.incref)(value.value) };
            value.value
        }
        Ok(None) => ptr::null_mut(),
        Err(error) => {
            if let (Ok(kind), Ok(message)) = (
                py.module("builtins").and_then(|m| m.attr("RuntimeError")),
                cstr(error),
            ) {
                unsafe { (api.set_error)(kind.value, message.as_ptr()) };
            }
            ptr::null_mut()
        }
    }
}
