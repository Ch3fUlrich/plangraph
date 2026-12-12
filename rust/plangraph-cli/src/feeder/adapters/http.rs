//! Keeper HTTP response decoding: status first, then body; the error names route and status.
use super::*;

pub const MERGE_INDEX_EXPIRED: &str = "merge_index_expired";
pub(super) const MERGE_INDEX_RUNNING: &str = "merge_index_running";

fn safe_diagnostic_field(raw: &str, max: usize) -> String {
    raw.chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || "?=&_./-+".contains(*ch))
        .take(max)
        .collect()
}

pub(super) fn http_response(raw: &[u8], route: &str) -> Result<Value, String> {
    let raw = raw.strip_suffix(b"\n").unwrap_or(raw);
    let mut parts = raw.rsplitn(4, |byte| *byte == b'\n');
    let tail = parts.next().ok_or("keeper response missing status")?;
    let before_tail = parts.next();
    let before_type = parts.next();
    let body_and_status = parts.next();
    let new_trailer = before_type
        .and_then(|status| std::str::from_utf8(status).ok())
        .and_then(|status| status.parse::<u16>().ok())
        .zip(
            std::str::from_utf8(tail)
                .ok()
                .and_then(|size| size.parse::<u64>().ok()),
        );
    let (body, status_text, content_type, reported_size) = if let Some((_, size)) = new_trailer {
        (
            body_and_status.unwrap_or_default(),
            before_type.unwrap_or_default(),
            before_tail.unwrap_or(b"unknown"),
            Some(size),
        )
    } else {
        // Compatibility for recorded responses using the original status-only trailer.
        let status = tail;
        let body_end = raw.len().saturating_sub(status.len() + 1);
        (&raw[..body_end], status, b"unknown".as_slice(), None)
    };
    let status = std::str::from_utf8(status_text)
        .ok()
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or("invalid HTTP status")?;
    let content_type =
        safe_diagnostic_field(std::str::from_utf8(content_type).unwrap_or("unknown"), 64);
    let route = safe_diagnostic_field(
        route
            .split('?')
            .next()
            .unwrap_or(route)
            .split('/')
            .next()
            .unwrap_or(route),
        80,
    );
    let body_size = reported_size.unwrap_or(body.len() as u64);
    let utc = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let diagnostic = format!("route={route} status={status} utc={utc} content_type={content_type} body_bytes={body_size}");
    if !(200..300).contains(&status) {
        if status >= 500 {
            return Err(format!("keeper HTTP error: {diagnostic}"));
        }
        // Valid 4xx JSON keeps the existing domain refusals; malformed bodies retain the HTTP status.
        let Ok(body) = serde_json::from_slice::<Value>(body) else {
            return Err(format!("keeper HTTP error: {diagnostic}"));
        };
        return http_error_body(route == "land", status, &body, diagnostic);
    }
    if body.is_empty() {
        return Err(format!(
            "keeper response missing required JSON: {diagnostic} line=1 column=0"
        ));
    }
    let body: Value = serde_json::from_slice(body).map_err(|error| {
        format!(
            "keeper response invalid JSON: {diagnostic} line={} column={}",
            error.line(),
            error.column()
        )
    })?;
    Ok(body)
}

/// Preserve keeper refusal details for landing while keeping feeder domain codes stable.
fn http_error_body(
    landing: bool,
    status: u16,
    body: &Value,
    diagnostic: String,
) -> Result<Value, String> {
    let code = body["error"].as_str().unwrap_or("");
    if landing && !code.is_empty() {
        if let Some(message) = body["msg"].as_str().filter(|msg| !msg.trim().is_empty()) {
            let message = message.replace(char::is_control, " ");
            return Err(format!(
                "item_refused:{} (HTTP {status}): {message}",
                safe_diagnostic_field(code, 80)
            ));
        }
    }
    if status == 409 && matches!(code, MERGE_INDEX_EXPIRED | MERGE_INDEX_RUNNING) {
        return Err(code.to_owned());
    }
    if body["msg"]
        .as_str()
        .is_some_and(|s| s.contains("cannot read decisions"))
    {
        return Err("keeper decisions unavailable".into());
    }
    if (400..500).contains(&status)
        && matches!(
            code,
            "bad_state" | "conflict" | "epoch_stale" | "stale" | "not_ready" | "locked"
        )
    {
        Err(format!("item_refused:{code}"))
    } else {
        Err(format!("keeper HTTP error: {diagnostic}"))
    }
}

#[cfg(test)]
mod http_response_tests {
    use super::http_response;

    const EMPTY_HTTP_RESPONSE: &[u8] =
        include_bytes!("../../../tests/fixtures/feeder-transport/empty-http-response.txt");
    const NON_JSON_HTTP_RESPONSE: &[u8] =
        include_bytes!("../../../tests/fixtures/feeder-transport/non-json-http-response.txt");
    const EMPTY_502_RESPONSE: &[u8] =
        include_bytes!("../../../tests/fixtures/feeder-transport/http-502-empty.txt");
    const NON_JSON_SUCCESS_RESPONSE: &[u8] = include_bytes!(
        "../../../tests/fixtures/feeder-transport/non-json-success-http-response.txt"
    );
    const EMPTY_204_RESPONSE: &[u8] =
        include_bytes!("../../../tests/fixtures/feeder-transport/empty-success-204.txt");

    #[test]
    fn empty_http_error_is_classified_before_json_decode() {
        let error = http_response(EMPTY_HTTP_RESPONSE, "snapshot?fmt=json").unwrap_err();
        assert!(error.contains("keeper HTTP error"), "{error}");
        assert!(error.contains("route=snapshot"), "{error}");
        assert!(error.contains("status=503"), "{error}");
        assert!(error.contains("content_type=application/json"), "{error}");
        assert!(error.contains("body_bytes=0"), "{error}");
        assert!(error.contains("utc="), "{error}");
        assert!(!error.contains("invalid JSON"), "{error}");

        let error = http_response(NON_JSON_HTTP_RESPONSE, "snapshot?fmt=json").unwrap_err();
        assert!(error.contains("status=502"), "{error}");
        assert!(error.contains("body_bytes=8"), "{error}");
        assert!(!error.contains("not-json"), "{error}");
    }

    #[test]
    fn non_json_http_body_reports_parse_position_without_echoing_body() {
        let error = http_response(NON_JSON_SUCCESS_RESPONSE, "snapshot?fmt=json").unwrap_err();
        assert!(error.contains("route=snapshot"), "{error}");
        assert!(error.contains("status=200"), "{error}");
        assert!(error.contains("content_type=text/plain"), "{error}");
        assert!(error.contains("body_bytes=8"), "{error}");
        assert!(error.contains("line=1 column=2"), "{error}");
        assert!(!error.contains("not-json"), "{error}");
    }

    #[test]
    fn html_502_names_status_before_parsing_the_body() {
        let html = b"<html>Bad Gateway</html>\n502\ntext/html\n24\n";
        let error = http_response(html, "snapshot?fmt=json").unwrap_err();
        assert!(error.contains("status=502"), "{error}");
        assert!(error.contains("route=snapshot"), "{error}");
        assert!(error.contains("content_type=text/html"), "{error}");
        assert!(error.contains("body_bytes=24"), "{error}");
        assert!(
            !error.contains("invalid JSON") && !error.contains("Bad Gateway"),
            "{error}"
        );
    }

    #[test]
    fn empty_502_names_status_and_metadata_without_query_or_body() {
        let error =
            http_response(EMPTY_502_RESPONSE, "snapshot?fmt=json&secret=fixture").unwrap_err();
        assert!(error.contains("route=snapshot"), "{error}");
        assert!(error.contains("status=502"), "{error}");
        assert!(error.contains("utc="), "{error}");
        assert!(error.contains("content_type=text/html"), "{error}");
        assert!(error.contains("body_bytes=0"), "{error}");
        let utc = error
            .split(" utc=")
            .nth(1)
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap();
        assert!(utc.ends_with('Z'), "{error}");
        assert!(!error.contains("secret"), "{error}");
        assert!(!error.contains("invalid JSON"), "{error}");
    }

    #[test]
    fn empty_204_requires_json_for_feeder_reads_and_writes() {
        for route in ["ready?fmt=json", "claim?fmt=json", "release?fmt=json"] {
            let error = http_response(EMPTY_204_RESPONSE, route).unwrap_err();
            assert!(error.contains("missing required JSON"), "{error}");
            assert!(error.contains("status=204"), "{error}");
            assert!(error.contains("body_bytes=0"), "{error}");
        }
    }
}
