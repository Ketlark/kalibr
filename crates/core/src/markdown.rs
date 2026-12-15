//! Minimal CommonMark fence recognition shared by the AGENTS.md and work-item-body scanners.

/// Opening code fence: returns the fence character and run length.
pub(crate) fn parse_opening_fence(line: &str) -> Option<(u8, usize)> {
    let after = strip_indent(line)?;
    let first = *after.as_bytes().first()?;
    if first != b'`' && first != b'~' {
        return None;
    }
    let run_len = after.bytes().take_while(|&b| b == first).count();
    if run_len < 3 {
        return None;
    }
    if first == b'`' && after[run_len..].contains('`') {
        return None;
    }
    Some((first, run_len))
}

/// Closing fence for a fence opened with `fence_char` repeated `open_len` times.
pub(crate) fn is_closing_fence(line: &str, fence_char: u8, open_len: usize) -> bool {
    let Some(after) = strip_indent(line) else {
        return false;
    };
    let run_len = after.bytes().take_while(|&b| b == fence_char).count();
    run_len >= open_len && after[run_len..].trim().is_empty()
}

/// Strip up to three leading spaces; `None` when the line is indented as a code block.
fn strip_indent(line: &str) -> Option<&str> {
    let spaces = line.bytes().take_while(|&b| b == b' ').count();
    (spaces <= 3).then(|| &line[spaces..])
}
