pub(super) use jcode_tui_markdown::rendered_text_width as line_display_width;

// Use the same units as the rendered cells. A joined emoji occupies one
// grapheme, not the sum of the widths of its component code points.
fn column_offset(text: &str, column: usize, include_partial: bool) -> usize {
    if column == 0 {
        return 0;
    }
    // Copy-all and multi-line selections usually take the entire row. Avoid
    // walking all its graphemes again just to recover the last byte offset.
    if column >= text.len() {
        return text.len();
    }
    // Check the next byte too: an ASCII letter may have a combining mark.
    if text.as_bytes()[..=column]
        .iter()
        .all(|b| (0x20..0x7f).contains(b))
    {
        return column;
    }
    if include_partial && column >= line_display_width(text) {
        return text.len();
    }
    let mut width = 0;
    for (i, grapheme) in unicode_segmentation::UnicodeSegmentation::grapheme_indices(text, true) {
        width += line_display_width(grapheme);
        if width > column {
            return if include_partial {
                i + grapheme.len()
            } else {
                i
            };
        }
        if width == column {
            return i + grapheme.len();
        }
    }
    text.len()
}

pub(super) fn display_col_to_byte_offset(text: &str, display_col: usize) -> usize {
    column_offset(text, display_col, false)
}

/// Include a wide grapheme if a selection ends inside its last display cell.
pub(super) fn display_col_to_byte_offset_inclusive(text: &str, display_col: usize) -> usize {
    column_offset(text, display_col, true)
}

pub(super) fn clamp_display_col(text: &str, display_col: usize) -> usize {
    display_col.min(line_display_width(text))
}

pub(super) fn display_col_slice(text: &str, start_col: usize, end_col: usize) -> &str {
    let start_byte = display_col_to_byte_offset(text, start_col);
    let end_byte = display_col_to_byte_offset(text, end_col);
    &text[start_byte..end_byte]
}

/// Copy-selection slice: the end column includes a wide character it lands
/// inside, so selecting up to the last cell of a CJK char copies that char.
pub(super) fn display_col_slice_copy(text: &str, start_col: usize, end_col: usize) -> &str {
    if end_col <= start_col {
        return "";
    }
    let start_byte = display_col_to_byte_offset(text, start_col);
    let end_byte = display_col_to_byte_offset_inclusive(text, end_col).max(start_byte);
    &text[start_byte..end_byte]
}

#[cfg(test)]
mod tests {
    use super::{
        clamp_display_col, display_col_slice, display_col_slice_copy, display_col_to_byte_offset,
        display_col_to_byte_offset_inclusive, line_display_width,
    };

    #[test]
    fn inclusive_offset_includes_partially_covered_wide_char() {
        let text = "你好世界";
        assert_eq!(display_col_to_byte_offset_inclusive(text, 0), 0);
        assert_eq!(display_col_to_byte_offset_inclusive(text, 1), "你".len());
        assert_eq!(display_col_to_byte_offset_inclusive(text, 2), "你".len());
        assert_eq!(display_col_to_byte_offset_inclusive(text, 7), text.len());
        assert_eq!(display_col_to_byte_offset_inclusive("abc", 2), 2);
    }

    #[test]
    fn copy_slice_keeps_last_cjk_char_when_end_is_inside_it() {
        // Issue #1766: the mouse can only reach col 7 (right half of 界).
        assert_eq!(display_col_slice_copy("你好世界", 0, 7), "你好世界");
        assert_eq!(display_col_slice_copy("你好世界", 0, 8), "你好世界");
        assert_eq!(display_col_slice_copy("你好世界", 2, 5), "好世");
        assert_eq!(display_col_slice_copy("a🙂bc", 0, 2), "a🙂");
        assert_eq!(display_col_slice_copy("a👍🏽b", 0, 2), "a👍🏽");
        assert_eq!(display_col_slice_copy("a👍🏽b", 0, 3), "a👍🏽");
        assert_eq!(display_col_slice_copy("a👍🏽b", 0, 4), "a👍🏽b");
        assert_eq!(display_col_slice_copy("abc", 0, 2), "ab");
        assert_eq!(display_col_slice_copy("你好", 1, 1), "");
    }

    #[test]
    fn copy_preserves_joined_emoji_and_combining_marks_at_both_edges() {
        let text = "👩‍💻 abcdef";
        assert_eq!(
            display_col_slice_copy(text, 0, line_display_width(text)),
            text
        );
        assert_eq!(display_col_slice_copy(text, 0, 1), "👩‍💻");
        assert_eq!(display_col_slice_copy(text, 1, 3), "👩‍💻 ");
        assert_eq!(display_col_slice_copy(text, 3, 6), "abc");
        assert_eq!(display_col_slice_copy("e\u{301}x", 0, 1), "e\u{301}");
        assert_eq!(display_col_slice_copy("e\u{301}x", 1, 2), "x");
        assert_eq!(display_col_slice_copy("a🇯🇵b", 1, 2), "🇯🇵");
    }

    #[test]
    fn line_display_width_counts_wide_chars() {
        assert_eq!(line_display_width("abc"), 3);
        assert_eq!(line_display_width("a🙂b"), 4);
    }

    #[test]
    fn display_col_to_byte_offset_stops_before_partial_wide_char() {
        let text = "a🙂b";

        assert_eq!(display_col_to_byte_offset(text, 0), 0);
        assert_eq!(display_col_to_byte_offset(text, 1), 1);
        assert_eq!(display_col_to_byte_offset(text, 2), 1);
        assert_eq!(display_col_to_byte_offset(text, 3), "a🙂".len());
        assert_eq!(display_col_to_byte_offset(text, 99), text.len());
    }

    #[test]
    fn clamp_display_col_caps_at_line_display_width() {
        assert_eq!(clamp_display_col("a🙂b", 99), 4);
        assert_eq!(clamp_display_col("a🙂b", 2), 2);
    }

    #[test]
    fn display_col_slice_respects_wide_char_boundaries() {
        let text = "a🙂bc";

        assert_eq!(display_col_slice(text, 0, 1), "a");
        assert_eq!(display_col_slice(text, 1, 3), "🙂");
        assert_eq!(display_col_slice(text, 2, 4), "🙂b");
        assert_eq!(display_col_slice(text, 3, 99), "bc");
    }
}
