//! Input checks preceding the Python Bash guard's command scanner.
use crate::{Env, Hook, HookError, HookOutput};
use serde_json::Value;
use std::ffi::OsStr;

const INPUT_LIMIT: usize = 8 * 1024 * 1024;

pub(super) struct BashInput;

impl Hook for BashInput {
    fn run(&self, bytes: &[u8], env: &Env) -> Result<HookOutput, HookError> {
        let strict = env
            .get(OsStr::new("PLANGRAPH_GUARD_FAIL_CLOSED"))
            .is_some_and(|v| v == "1");
        let (exit_code, stderr) = if bytes.len() > INPUT_LIMIT {
            (2, format!("bash-guard: DENIED - hook input is larger than {INPUT_LIMIT} bytes; the guard fails closed.\n"))
        } else {
            // Python's JSON syntax diagnostics have their own byte-for-byte contract.
            let payload: Value =
                serde_json::from_slice(bytes).map_err(|_| HookError::NotImplemented)?;
            let validation_error = if !payload.is_object() {
                Some("bash-guard: hook input is not a JSON object, allowing\n")
            } else if payload["tool_name"] != "Bash" {
                None
            } else if !payload["tool_input"].is_object() {
                Some("bash-guard: Bash tool_input missing or malformed, allowing\n")
            } else if payload["tool_input"]["command"]
                .as_str()
                .is_none_or(str::is_empty)
            {
                Some("")
            } else {
                return Err(HookError::NotImplemented);
            };
            match validation_error {
                Some(_) if strict => (1, String::new()),
                Some(note) => (0, note.to_owned()),
                None => (0, String::new()),
            }
        };
        Ok(HookOutput {
            exit_code,
            stdout: String::new(),
            stderr,
        })
    }
}
