use super::{is_closing_fence, parse_opening_fence};
use std::borrow::Cow;

pub(crate) fn escape_currency_dollars(text: &str) -> Cow<'_, str> {
    if !text.contains('$') {
        return Cow::Borrowed(text);
    }

    // Only ASCII delimiters matter. Copy the original UTF-8 slices between
    // edits, rather than expanding the whole answer to a Vec<char>.
    let mut out = String::new();
    let mut copied = 0;
    let mut in_code_fence = false;
    let mut inline_code_len = 0usize;
    let mut at_line_start = true;
    let mut leading_spaces = 0usize;
    let mut bytes = text.bytes().enumerate().peekable();
    while let Some((i, c)) = bytes.next() {
        match c {
            b'\n' => {
                at_line_start = true;
                leading_spaces = 0;
                continue;
            }
            b' ' | b'\t' if at_line_start => {
                leading_spaces += 1;
                continue;
            }
            b'`' => {
                let mut run = 1;
                while bytes.next_if(|&(_, b)| b == b'`').is_some() {
                    run += 1;
                }
                if inline_code_len == 0 {
                    if at_line_start && leading_spaces <= 3 && run >= 3 {
                        in_code_fence = !in_code_fence;
                    } else {
                        inline_code_len = run;
                    }
                } else if inline_code_len == run {
                    inline_code_len = 0;
                }
            }
            b'$' if !in_code_fence && inline_code_len == 0 => {
                // Consume display-math pairs together, even in a run of dollars.
                if bytes.next_if(|&(_, b)| b == b'$').is_none()
                    && bytes.peek().is_some_and(|(_, b)| b.is_ascii_digit())
                    && text[..i].bytes().rev().take_while(|&b| b == b'\\').count() % 2 == 0
                {
                    if copied == 0 {
                        out.reserve(text.len() + 16);
                    }
                    out.push_str(&text[copied..i]);
                    out.push_str("\\$");
                    copied = i + 1;
                }
            }
            _ => {}
        }
        at_line_start = false;
    }
    if copied == 0 {
        return Cow::Borrowed(text);
    }
    out.push_str(&text[copied..]);
    Cow::Owned(out)
}

pub(crate) fn looks_like_line_oriented_transcript_line(line: &str) -> bool {
    let trimmed = line.trim_start();
    if trimmed.is_empty() {
        return false;
    }

    if trimmed.starts_with("tool:")
        || trimmed.starts_with("tools:")
        || trimmed.starts_with("broadcast from ")
    {
        return true;
    }

    matches!(trimmed.chars().next(), Some('✓' | '✗' | '┌' | '│' | '└'))
}

pub(crate) fn preserve_line_oriented_softbreaks(text: &str) -> Cow<'_, str> {
    if !text
        .split('\n')
        .any(looks_like_line_oriented_transcript_line)
    {
        return Cow::Borrowed(text);
    }

    let mut out = String::with_capacity(text.len());
    let mut lines = text.split('\n').peekable();
    let mut prev_line: Option<&str> = None;
    let mut in_code_fence = false;
    let mut fence_char = '\0';
    let mut fence_len = 0usize;

    while let Some(line) = lines.next() {
        let next_line = lines.peek().copied();
        let prev_log_like = prev_line.is_some_and(looks_like_line_oriented_transcript_line);
        let next_log_like = next_line.is_some_and(looks_like_line_oriented_transcript_line);
        let line_log_like = looks_like_line_oriented_transcript_line(line);
        let entering_log_block = !in_code_fence
            && line_log_like
            && !prev_log_like
            && prev_line.is_some_and(|prev| !prev.trim().is_empty());
        let leaving_log_block = !in_code_fence
            && line_log_like
            && !next_log_like
            && next_line.is_some_and(|next| !next.trim().is_empty());
        let preserve_softbreak = !in_code_fence && line_log_like && next_log_like;

        if entering_log_block && !out.ends_with("\n\n") {
            out.push('\n');
        }

        out.push_str(line);
        if next_line.is_some() {
            if preserve_softbreak && !line.ends_with("  ") {
                out.push_str("  ");
            }
            out.push('\n');
            if leaving_log_block {
                out.push('\n');
            }
        }

        if in_code_fence {
            if is_closing_fence(line, fence_char, fence_len) {
                in_code_fence = false;
                fence_char = '\0';
                fence_len = 0;
            }
        } else if let Some((marker, min_len)) = parse_opening_fence(line) {
            in_code_fence = true;
            fence_char = marker;
            fence_len = min_len;
        }
        prev_line = Some(line);
    }

    Cow::Owned(out)
}
