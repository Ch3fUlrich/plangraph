//! Patch ranges and hunk rendering for the review planner.
use super::MeasuredPatch;

#[derive(Clone)]
pub(super) struct Fragment<'a> {
    pub(super) file: &'a MeasuredPatch,
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) changed_lines: usize,
    header: &'a [u8],
    hunk_header: Option<String>,
}

impl Fragment<'_> {
    pub(super) fn append(&self, payload: &mut Vec<u8>, include_file_header: bool) {
        if include_file_header {
            payload.extend(self.header);
        }
        if let Some(header) = &self.hunk_header {
            payload.extend(header.as_bytes());
        }
        payload.extend(&self.file.bytes[self.start..self.end]);
    }

    pub(super) fn exempt(&self) -> bool {
        self.file.generated
            || self
                .file
                .paths
                .iter()
                .all(|path| path == ".docs-map" || path.ends_with(".lock"))
    }
}

fn changes(line: &[u8]) -> bool {
    line.starts_with(b"+") || line.starts_with(b"-")
}

pub(super) fn fragments(file: &MeasuredPatch, limit: usize) -> Result<Vec<Fragment<'_>>, String> {
    let mut offset = 0;
    let mut hunks = Vec::new();
    for line in file.bytes.split_inclusive(|&b| b == b'\n') {
        if line.starts_with(b"@@ ") {
            hunks.push(offset);
        }
        offset += line.len();
    }
    let Some(&first) = hunks.first() else {
        return Ok(vec![Fragment {
            file,
            start: 0,
            end: file.bytes.len(),
            changed_lines: 0,
            header: &[],
            hunk_header: None,
        }]);
    };
    hunks.push(offset);
    let mut result = Vec::new();
    for window in hunks.windows(2) {
        let (start, end) = (window[0], window[1]);
        let bytes = &file.bytes[start..end];
        let changed_lines = bytes
            .split(|&b| b == b'\n')
            .filter(|line| changes(line))
            .count();
        let fragment = Fragment {
            file,
            start,
            end,
            changed_lines,
            header: &file.bytes[..first],
            hunk_header: None,
        };
        if fragment.exempt() || changed_lines <= limit {
            result.push(fragment);
        } else {
            split_hunk(fragment, limit, &mut result)?;
        }
    }
    Ok(result)
}

/// A hunk larger than the limit has to be divided at changed-line boundaries.
fn split_hunk<'a>(
    fragment: Fragment<'a>,
    limit: usize,
    result: &mut Vec<Fragment<'a>>,
) -> Result<(), String> {
    let bytes = &fragment.file.bytes[fragment.start..fragment.end];
    let header_end = bytes
        .iter()
        .position(|byte| *byte == b'\n')
        .ok_or("invalid hunk header")?
        + 1;
    let header = std::str::from_utf8(&bytes[..header_end]).map_err(|_| "invalid hunk header")?;
    let mut ranges = header.split_ascii_whitespace().skip(1);
    let start = |word: Option<&str>, sign| -> Result<usize, String> {
        word.and_then(|s| s.strip_prefix(sign))
            .and_then(|s| s.split(',').next())
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| "invalid hunk start".into())
    };
    let mut old = start(ranges.next(), '-')?;
    let mut new = start(ranges.next(), '+')?;
    let mut old_count = 0;
    let mut new_count = 0;
    let mut count = 0;
    let mut begin = fragment.start + header_end;
    let mut offset = begin;
    let piece = |start, end, changed_lines, old, new, old_count, new_count| Fragment {
        start,
        end,
        changed_lines,
        hunk_header: Some(format!("@@ -{old},{old_count} +{new},{new_count} @@\n")),
        ..fragment.clone()
    };
    for line in bytes[header_end..].split_inclusive(|&b| b == b'\n') {
        if count == limit && changes(line) {
            result.push(piece(begin, offset, count, old, new, old_count, new_count));
            old += old_count;
            new += new_count;
            old_count = 0;
            new_count = 0;
            count = 0;
            begin = offset;
        }
        count += usize::from(changes(line));
        old_count += usize::from(matches!(line.first(), Some(b'-' | b' ')));
        new_count += usize::from(matches!(line.first(), Some(b'+' | b' ')));
        offset += line.len();
    }
    result.push(piece(begin, offset, count, old, new, old_count, new_count));
    Ok(())
}
