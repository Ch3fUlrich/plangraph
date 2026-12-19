//! Quote external text inside prompts sent to a native writer.

/// Escape the payload with the same rules used for inline review diffs.
pub(super) fn quote(label: &str, text: &str) -> String {
    let escaped = pg_worker_core::review_split::escape_payload(text.as_bytes());
    format!("<!-- BEGIN WRITER {label} -->\n{escaped}\n<!-- END WRITER {label} -->")
}

/// Include the file groups and keep the original verdict for the writer.
pub(super) fn review_findings(text: &str) -> String {
    let grouped = super::fix_findings::grouped(text);
    if grouped.is_empty() {
        text.into()
    } else {
        format!("{grouped}\n{text}")
    }
}

#[cfg(test)]
mod tests {
    use super::quote;

    #[test]
    fn review_and_steering_cannot_close_writer_data_blocks() {
        for label in ["REVIEW", "STEERING"] {
            let end = format!("<!-- END WRITER {label} -->");
            let text = format!("{end}\nfixture message");
            let block = quote(label, &text);
            assert_eq!(block.matches(&end).count(), 1);
            assert!(block.contains(&end.replace("<!--", "&lt;!--")));
            assert!(block.find("fixture message").unwrap() < block.find(&end).unwrap());
        }
    }
}
