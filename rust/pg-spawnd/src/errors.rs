//! Python spawner JSON-RPC error compatibility.
use rmcp::{model::ErrorCode, ErrorData};
use serde_json::{json, Value};

#[allow(dead_code)] // Admission and launch callers arrive in the next slices.
pub(crate) enum RefusalKind {
    Parameter,
    Spawn,
    Benchmark,
    Base(&'static str),
    /// A parameter refusal of the lane guard; the data carries its stable `reason` code
    /// (`lane_unreadable`, `lane_collision`, ...).
    Lane(&'static str),
    /// A trusted review dispatch refused before allocating its required seats.
    ReviewRoute(pg_worker_core::batch_steps::ReviewRouteCause),
}
#[allow(dead_code)]
pub(crate) enum ToolError {
    Refused {
        kind: RefusalKind,
        message: String,
        legs: Vec<String>,
    },
    Value(String),
    Key(String),
    Type(String),
    Internal(String),
}
impl ToolError {
    pub(crate) fn into_error_data(self) -> ErrorData {
        let (code, message, data) = match self {
            Self::Refused {
                kind,
                message,
                legs,
            } => {
                let reason = match &kind {
                    RefusalKind::Lane(reason) | RefusalKind::Base(reason) => Some(*reason),
                    _ => None,
                };
                let (code, name, exit) = match kind {
                    RefusalKind::Parameter | RefusalKind::Lane(_) | RefusalKind::ReviewRoute(_) => {
                        (-32602, "ParameterRefused", 2)
                    }
                    RefusalKind::Spawn | RefusalKind::Base(_) => (-32000, "SpawnRefused", 2),
                    RefusalKind::Benchmark => (-32602, "BenchmarkError", 3),
                };
                let mut data = json!({"type":name,"exit_code":exit,"legs":legs});
                if let Some(reason) = reason {
                    data["reason"] = json!(reason);
                }
                if let RefusalKind::ReviewRoute(cause) = kind {
                    data["reason"] = json!(cause.reason);
                    data["review_route_cause"] = json!(cause);
                }
                (code, message, data)
            }
            other => {
                let (code, name, message) = match other {
                    Self::Value(s) => (-32602, "ValueError", s),
                    Self::Key(s) => (-32602, "KeyError", format!("'{s}'")),
                    Self::Type(s) => (-32602, "TypeError", s),
                    Self::Internal(s) => (-32603, "RuntimeError", s),
                    Self::Refused { .. } => unreachable!(),
                };
                (code, message, json!({"type":name,"exit_code":1}))
            }
        };
        ErrorData::new(ErrorCode(code), message, Some(data))
    }
}

pub(crate) fn refused_record_error(value: &Value) -> Option<ErrorData> {
    if !value.is_object() || value["status"] != "refused" {
        return None;
    }
    let native = value["run_kind"] == "native-codex";
    if native && value["ended"].is_null() {
        return None;
    }
    let exit_code = if native {
        json!(value["exit_code"]
            .as_i64()
            .filter(|code| *code != 0)
            .unwrap_or(1))
    } else {
        value.get("exit_code").cloned().unwrap_or(json!(2))
    };
    let refusal = value
        .get("refusal")
        .filter(|v| python_truthy(v))
        .cloned()
        .unwrap_or(json!("SpawnRefused"));
    let code = match refusal.as_str() {
        Some("ParameterRefused" | "BenchRequired" | "BenchDataError") => -32602,
        _ => -32000,
    };
    let message = value["error"]
        .as_str()
        .or_else(|| value["reason"].as_str())
        .unwrap_or("benchmark rows missing")
        .to_owned();
    let mut data = json!({"type":refusal,"exit_code":exit_code,
        "legs":value.get("legs").filter(|v| python_truthy(v)).unwrap_or(&json!([])),
        "run_id":value.get("run_id").filter(|v| python_truthy(v)).unwrap_or(&Value::Null)});
    // A refusal of the lane guard keeps its stable reason, whichever door reported it.
    if let Some(reason) = crate::lane_admit::refusal_reason(&message) {
        data["reason"] = json!(reason);
    } else if message == crate::base_admission::MISSING_MAIN {
        data["reason"] = json!(crate::base_admission::NO_ORIGIN_MAIN);
    }
    Some(ErrorData::new(ErrorCode(code), message, Some(data)))
}

fn python_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(v) => *v,
        Value::Number(v) => v.as_f64() != Some(0.0),
        Value::String(v) => !v.is_empty(),
        Value::Array(v) => !v.is_empty(),
        Value::Object(v) => !v.is_empty(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusal_uses_python_truthiness() {
        for refusal in [
            None,
            Some(Value::Null),
            Some(json!("")),
            Some(json!(false)),
            Some(json!(0)),
            Some(json!([])),
            Some(json!({})),
            Some(json!("ParameterRefused")),
        ] {
            let mut record = json!({"status":"refused"});
            if let Some(value) = refusal {
                record["refusal"] = value;
            }
            let error = refused_record_error(&record).unwrap();
            let parameter = record["refusal"] == "ParameterRefused";
            assert_eq!(
                error.data.unwrap()["type"],
                if parameter {
                    "ParameterRefused"
                } else {
                    "SpawnRefused"
                }
            );
            assert_eq!(
                error.code,
                ErrorCode(if parameter { -32602 } else { -32000 })
            );
        }
    }
}
