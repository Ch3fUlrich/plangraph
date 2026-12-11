//! Render review output from the stored answer or the harness event stream.
use serde_json::Value;

/// Return material already saved by the runner. Diagnostic-only frames are not answer text.
pub fn record_answer(record: &Value) -> Option<String> {
    let raw = record["stdout_tail"]
        .as_str()
        .filter(|s| !s.trim().is_empty())?;
    if raw.trim_start().starts_with('{') {
        extract_review_text_from_live_log(raw)
    } else {
        Some(raw.to_owned())
    }
}

/// The leg selected for the completed run and the harness that rendered its answer.
pub fn review_leg(record: &Value) -> &Value {
    record
        .get("chosen_leg")
        .filter(|leg| leg.is_object())
        .or_else(|| {
            record["attempts"]
                .as_array()
                .and_then(|attempts| attempts.last())
                .map(|attempt| &attempt["leg"])
        })
        .unwrap_or(&Value::Null)
}

/// Render the archived log according to the completed run's actual harness.
pub fn render_review(record: &Value, log: &str) -> Option<String> {
    match review_leg(record)["harness"].as_str() {
        Some("codex") => codex_json(log).or_else(|| codex_terminal(log)),
        harness => extract(log, harness),
    }
}

fn codex_json(log: &str) -> Option<String> {
    let mut answer = None;
    let mut completed = None;
    for line in log.lines().filter(|line| !line.trim().is_empty()) {
        let event: Value = serde_json::from_str(line).ok()?;
        match event["type"].as_str() {
            Some("turn.started" | "turn.failed") => {
                answer = None;
                completed = None;
            }
            Some("item.completed") if event["item"]["type"] == "agent_message" => {
                answer = event["item"]["text"].as_str().map(str::to_owned);
            }
            Some("turn.completed") => completed = answer.take(),
            _ => {}
        }
    }
    completed
}

fn codex_terminal(log: &str) -> Option<String> {
    let lines: Vec<&str> = log.lines().collect();
    for (header, pair) in lines.windows(2).enumerate().rev() {
        let n = pair[1].trim();
        if pair[0].trim() != "tokens used"
            || n.is_empty()
            || !n.bytes().all(|byte| byte.is_ascii_digit() || byte == b',')
            || !n.bytes().any(|byte| byte.is_ascii_digit())
        {
            continue;
        }
        // Codex prints the final answer again after usage. The earlier copy has a `codex` boundary.
        let boundary = lines[..header]
            .iter()
            .rposition(|line| line.trim() == "codex")?;
        let rendered = lines[header + 2..].join("\n");
        let answer = if rendered.trim().is_empty() {
            lines[boundary + 1..header].join("\n")
        } else {
            rendered
        };
        return (!answer.trim().is_empty()).then_some(answer);
    }
    None
}

/// Extract rendered review answer text from claude, agy, or opencode `live.log` NDJSON.
pub fn extract_review_text_from_live_log(live_log: &str) -> Option<String> {
    extract(live_log, None)
}

/// Render the answer, allowing known archival damage only for the identified harness.
fn extract(live_log: &str, harness: Option<&str>) -> Option<String> {
    let mut result: Option<String> = None;
    let mut oc_event_log = false;
    let mut oc_texts: Vec<String> = Vec::new();
    let mut delta_id: Option<String> = None;
    let mut previous_was_anonymous = false;
    let mut oc_completed: Option<String> = None;
    let mut oc_stopped = false;

    for line in live_log.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let Ok(frame) = serde_json::from_str::<Value>(line) else {
            // Some saved AGY progress text has invalid escapes. A broken terminal frame is
            // still an unreadable review, even if an earlier result succeeded.
            let line = line.trim();
            if harness == Some("agy") && line.starts_with(r#"{"event":"step_update""#) {
                continue;
            }
            // The live-log scrubber can withhold a long line or break a tool frame's JSON.
            // A later answer can recover, but an answer before the gap cannot count.
            if harness == Some("opencode")
                && (line == "[autoos:overlong line withheld]"
                    || line.starts_with(r#"{"type":"tool_use","#))
            {
                result = None;
                oc_texts.clear();
                delta_id = None;
                previous_was_anonymous = false;
                oc_completed = None;
                oc_stopped = false;
                continue;
            }
            return None;
        };
        let prior_was_anonymous = std::mem::take(&mut previous_was_anonymous);
        if frame["event"] == "result" {
            result = if frame["result"]["status"] == "SUCCESS" {
                frame["result"]["response"].as_str().map(str::to_owned)
            } else {
                None
            };
        } else if frame["type"] == "result" {
            result = if frame["is_error"] == false {
                frame["result"].as_str().map(str::to_owned)
            } else {
                None
            };
        } else if let (Some(kind), Some(part)) = (
            frame["type"].as_str(),
            frame.get("part").and_then(Value::as_object),
        ) {
            match kind {
                "step_start" => {
                    oc_event_log = true;
                    oc_texts.clear();
                    delta_id = None;
                    if !oc_stopped {
                        oc_completed = None;
                    }
                }
                "text" | "text-delta" | "text_delta" => {
                    if let Some(text) = part.get("text").and_then(Value::as_str) {
                        oc_texts.push(text.to_owned());
                        delta_id = None;
                        if !text.trim().is_empty() {
                            oc_completed = None;
                        }
                    } else if let Some(delta) = part.get("delta").and_then(Value::as_str) {
                        let id = part.get("id").and_then(Value::as_str);
                        let continues_part =
                            id.map_or(prior_was_anonymous, |id| delta_id.as_deref() == Some(id));
                        match oc_texts.last_mut() {
                            Some(text) if continues_part => text.push_str(delta),
                            _ => oc_texts.push(delta.to_owned()),
                        }
                        delta_id = id.map(str::to_owned);
                        previous_was_anonymous = id.is_none();
                        oc_completed = None;
                    }
                }
                "tool_use" => {
                    oc_completed = None;
                }
                "step_finish" => {
                    oc_event_log = true;
                    oc_stopped = part.get("reason").and_then(Value::as_str) == Some("stop");
                    if oc_stopped {
                        if oc_texts.iter().any(|t| !t.trim().is_empty()) {
                            oc_completed = Some(oc_texts.join("\n"));
                        }
                    } else {
                        oc_completed = Some(oc_texts.join("\n"));
                    }
                }
                _ => {}
            }
        }
    }

    if let Some(text) = result {
        return Some(text);
    }
    if oc_event_log {
        return oc_completed.filter(|t| !t.trim().is_empty());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A complete answer following the gap can count. Any gap after it clears the verdict.
    #[test]
    fn opencode_review_recovers_after_redacted_tool_frames() {
        let record = json!({"chosen_leg":{"harness":"opencode"}});
        let log = [
            "[autoos:overlong line withheld]",
            r#"{"type":"step_start","part":{}}"#,
            r#"{"type":"tool_use","part":{"metadata":[REDACTED]}}"#,
            r#"{"type":"step_finish","part":{"reason":"tool-calls"}}"#,
            r#"{"type":"step_start","part":{}}"#,
            r#"{"type":"text","part":{"text":"VERDICT: REQUEST_CHANGES"}}"#,
            r#"{"type":"step_finish","part":{"reason":"stop"}}"#,
        ]
        .join("\n");
        assert_eq!(
            render_review(&record, &log).as_deref(),
            Some("VERDICT: REQUEST_CHANGES")
        );
        for broken in [
            r#"{"type":"text","part":[REDACTED]}"#,
            r#"{"type":"step_finish","part":[REDACTED]}"#,
            r#"{"type":"tool_use","part":[REDACTED]}"#,
            "[autoos:overlong line withheld]",
        ] {
            assert_eq!(render_review(&record, &format!("{log}\n{broken}")), None);
        }
    }

    fn split_log(id: Option<&str>) -> String {
        let delta = |text| match id {
            Some(id) => json!({"type":"text","part":{"id":id,"delta":text}}),
            None => json!({"type":"text","part":{"delta":text}}),
        };
        [
            json!({"type":"step_start","part":{}}),
            delta("VER"),
            delta("DICT: PASS"),
            json!({"type":"step_finish","part":{"reason":"stop"}}),
        ]
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n")
    }

    #[test]
    fn rendered_record_takes_precedence_over_split_stream() {
        let log = split_log(Some("text-1"));
        assert!(!log.contains("VERDICT:"));
        let available = json!({"stdout_tail":"VERDICT: PASS"});
        assert_eq!(record_answer(&available).as_deref(), Some("VERDICT: PASS"));
        let missing = json!({"stdout_tail":"Findings only"});
        assert_eq!(record_answer(&missing).as_deref(), Some("Findings only"));
        assert_eq!(record_answer(&json!({"stdout_tail":"  "})), None);
    }

    #[test]
    fn joins_deltas_of_the_same_text_part() {
        assert_eq!(
            extract_review_text_from_live_log(&split_log(Some("text-1"))).as_deref(),
            Some("VERDICT: PASS")
        );
    }
    #[test]
    fn joins_consecutive_deltas_without_part_ids() {
        let log = split_log(None);
        assert_eq!(
            extract_review_text_from_live_log(&log).as_deref(),
            Some("VERDICT: PASS")
        );
    }
    #[test]
    fn identified_part_continues_across_metadata() {
        let log = split_log(Some("text-1"));
        let mut lines: Vec<_> = log.lines().collect();
        lines.insert(2, r#"{"type":"heartbeat"}"#);
        assert_eq!(
            extract_review_text_from_live_log(&lines.join("\n")).as_deref(),
            Some("VERDICT: PASS")
        );
    }
}
