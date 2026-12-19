/// A path as text without loss: a backslash is `\\`, and each byte that is not valid UTF-8 is
/// `\xNN`, so two different paths never give the same text.
pub(in crate::native_writer_host) fn lossless_path(bytes: &[u8]) -> String {
    let mut text = String::new();
    let mut rest = bytes;
    while !rest.is_empty() {
        let (valid, bad) = match std::str::from_utf8(rest) {
            Ok(valid) => (valid, 0),
            Err(e) => (
                std::str::from_utf8(&rest[..e.valid_up_to()]).unwrap_or_default(),
                e.error_len().unwrap_or(rest.len() - e.valid_up_to()),
            ),
        };
        text.push_str(&valid.replace('\\', "\\\\"));
        let end = valid.len() + bad;
        for byte in &rest[valid.len()..end] {
            text.push_str(&format!("\\x{byte:02x}"));
        }
        rest = &rest[end..];
    }
    text
}
