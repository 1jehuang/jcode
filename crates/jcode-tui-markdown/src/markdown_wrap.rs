use jcode_tui_workspace::color_support::rgb;
use ratatui::prelude::*;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub fn wrap_line(
    mut line: Line<'static>,
    width: usize,
    repeated_gutter_prefix: impl Fn(&Line<'static>) -> Option<(Vec<Span<'static>>, usize)>,
) -> Vec<Line<'static>> {
    if width == 0 {
        return vec![line];
    }

    join_split_cells(&mut line.spans);
    let alignment = line.alignment;

    let repeated_prefix = repeated_gutter_prefix(&line).and_then(|(prefix_spans, prefix_width)| {
        if prefix_width == 0 || prefix_width >= width {
            None
        } else {
            Some((prefix_spans, prefix_width))
        }
    });

    // A gutter-only source line is intentional spacing inside a quote/code
    // block, not an empty continuation produced by wrapping.
    if let Some((_, prefix_width)) = &repeated_prefix
        && line.width() <= *prefix_width
    {
        return vec![line];
    }

    let seed_repeated_prefix =
        |current_spans: &mut Vec<Span<'static>>, current_width: &mut usize, pending: &mut bool| {
            if *pending {
                if let Some((prefix_spans, prefix_width)) = &repeated_prefix {
                    current_spans.extend(prefix_spans.iter().cloned());
                    *current_width = *prefix_width;
                }
                *pending = false;
            }
        };

    if let Some(balanced) = wrap_line_balanced(&line, width) {
        return balanced;
    }

    let initial_prefix_width = repeated_prefix
        .as_ref()
        .map(|(_, prefix_width)| *prefix_width)
        .unwrap_or(0);

    if fits_with_content(&line.spans, width, initial_prefix_width) {
        // As in push_merged_span, skip empty spans and coalesce equal styles,
        // but move the original text instead of copying it through word tokens.
        let mut spans = line.spans;
        spans.retain_mut(|span| {
            // A truncated preview can own a much larger backing allocation.
            if let std::borrow::Cow::Owned(text) = &mut span.content
                && text.capacity() / 2 > text.len().max(64)
            {
                text.shrink_to_fit();
            }
            !span.content.is_empty()
        });
        spans.dedup_by(|next, prev| {
            if prev.style != next.style {
                return false;
            }
            prev.content.to_mut().push_str(&next.content);
            true
        });
        if spans.capacity() / 2 > spans.len() {
            spans.shrink_to_fit();
        }
        return vec![Line {
            alignment,
            spans,
            ..Line::default()
        }];
    }

    // Tokenize the line into whitespace-delimited words (with their
    // trailing spaces) so that words are kept intact even when they span
    // multiple styled spans. Breaking only happens at whitespace, and words
    // wider than the available width are split at grapheme boundaries.
    let tokens = tokenize_wrap_words(&line.spans);

    let mut result: Vec<Line<'static>> = Vec::new();
    // Only the first row uses this capacity, not the entire paragraph.
    let mut current_spans = Vec::with_capacity(line.spans.len().min(width));
    let mut current_width = 0usize;
    let mut current_has_content = false;
    let mut pending_repeated_prefix = false;

    let flush_line = |result: &mut Vec<Line<'static>>,
                      current_spans: &mut Vec<Span<'static>>,
                      current_width: &mut usize,
                      current_has_content: &mut bool,
                      pending_repeated_prefix: &mut bool| {
        let mut new_line = Line::from(std::mem::take(current_spans));
        if let Some(align) = alignment {
            new_line = new_line.alignment(align);
        }
        result.push(new_line);
        *current_width = 0;
        *current_has_content = false;
        *pending_repeated_prefix = repeated_prefix.is_some();
    };

    for token in tokens {
        let token_width = token.word.width + token.spaces.width;

        // If the whole token (word + trailing spaces) does not fit on the
        // current line and the line already has content, wrap first so the
        // word starts on a fresh line (keeping it intact when possible).
        if current_width + token_width > width && current_has_content {
            flush_line(
                &mut result,
                &mut current_spans,
                &mut current_width,
                &mut current_has_content,
                &mut pending_repeated_prefix,
            );
        }

        seed_repeated_prefix(
            &mut current_spans,
            &mut current_width,
            &mut pending_repeated_prefix,
        );
        if token.word.width > width.saturating_sub(current_width) {
            // Breaking a joined emoji in two also shifts the raw copy map:
            // the individual pieces can occupy more cells than the source.
            // Only materialize the final slice for each style on each row.
            let mut first_piece = true;
            let append = |out: &mut Vec<Span<'static>>, part: &str, style, first| {
                if first {
                    out.push(Span::styled(part.to_owned(), style));
                } else {
                    push_merged_span(out, part, style);
                }
            };
            for (text, style) in token.word.pieces() {
                let mut start = 0;
                for (i, cell_width) in word_cells(text) {
                    if current_width + cell_width > width && current_width > 0 {
                        if start < i {
                            append(&mut current_spans, &text[start..i], style, first_piece);
                        }
                        start = i;
                        first_piece = true;
                        // Don't emit a row containing only the repeated gutter.
                        if current_has_content {
                            flush_line(
                                &mut result,
                                &mut current_spans,
                                &mut current_width,
                                &mut current_has_content,
                                &mut pending_repeated_prefix,
                            );
                            seed_repeated_prefix(
                                &mut current_spans,
                                &mut current_width,
                                &mut pending_repeated_prefix,
                            );
                        }
                    }
                    current_width += cell_width;
                    current_has_content |= current_width > initial_prefix_width;
                }
                append(&mut current_spans, &text[start..], style, first_piece);
                first_piece = false;
            }
        } else {
            token.word.append_to(&mut current_spans);
            current_width += token.word.width;
            if current_width > initial_prefix_width {
                current_has_content = true;
            }
        }
        // Trailing spaces contribute width but don't create a content row.
        token.spaces.append_to(&mut current_spans);
        current_width += token.spaces.width;
    }

    if !current_spans.is_empty() && current_has_content {
        let mut new_line = Line::from(current_spans);
        if let Some(align) = alignment {
            new_line = new_line.alignment(align);
        }
        result.push(new_line);
    }

    if result.is_empty() {
        let mut empty_line = Line::from("");
        if let Some(align) = alignment {
            empty_line = empty_line.alignment(align);
        }
        result.push(empty_line);
    }

    result
}

// Ratatui segments each span independently, while selection uses the plain
// row. If a style change cuts a grapheme, keep its continuation in the
// style of its first character. Only move split cells, never flatten a line.
fn join_split_cells(spans: &mut [Span<'static>]) {
    use std::borrow::Cow;
    use unicode_segmentation::{GraphemeCursor, GraphemeIncomplete};

    let mut nonempty = spans.iter_mut().filter(|s| !s.content.is_empty());
    let Some(mut left) = nonempty.next() else {
        return;
    };
    for right in nonempty {
        let mut moved = 0;
        for (offset, ch) in right.content.char_indices() {
            let n = left.content.len();
            if ch.is_ascii() && left.content.as_bytes()[n - 1].is_ascii() {
                break;
            }
            // Previous boundaries are already whole, so the left span
            // contains all the context needed at this boundary.
            let tail = &right.content[offset..];
            let mut cursor = GraphemeCursor::new(n, n + tail.len(), true);
            if let Err(GraphemeIncomplete::PreContext(_)) = cursor.is_boundary(tail, n) {
                cursor.provide_context(&left.content, 0);
            }
            if cursor.is_boundary(tail, n) != Ok(false) {
                break;
            }
            left.content.to_mut().push(ch);
            moved += ch.len_utf8();
        }
        if moved == right.content.len() {
            right.content = Cow::Borrowed("");
            continue;
        }
        if moved > 0 {
            match &mut right.content {
                Cow::Borrowed(text) => *text = &text[moved..],
                Cow::Owned(text) => {
                    text.drain(..moved);
                }
            }
        }
        left = right;
    }
}

// Segment a word only when it must break across rows.
fn word_cells(text: &str) -> impl Iterator<Item = (usize, usize)> + '_ {
    let (ascii, unicode) = if text.is_ascii() {
        (text, "")
    } else {
        ("", text)
    };
    ascii
        .bytes()
        .enumerate()
        .map(|(i, b)| (i, usize::from(!b.is_ascii_control())))
        .chain(unicode.grapheme_indices(true).map(|(i, cell)| {
            (
                i,
                if cell.starts_with(char::is_control) {
                    0
                } else {
                    cell.width()
                },
            )
        }))
}

/// Width in rendered columns. Like Ratatui’s styled graphemes, count joined
/// emoji together and omit control characters without deleting them from source.
pub fn rendered_text_width(text: &str) -> usize {
    if text.bytes().all(|b| (0x20..0x7f).contains(&b)) {
        return text.len();
    }
    text.split(char::is_control)
        .map(UnicodeWidthStr::width)
        .sum()
}

fn fits_with_content(spans: &[Span<'_>], width: usize, prefix: usize) -> bool {
    let mut columns = 0;
    let mut has_content = false;
    for span in spans {
        let text = span.content.as_ref();
        let before = columns;
        columns += rendered_text_width(text);
        if columns > width {
            return false;
        }
        // The slow path does not emit trailing whitespace as its own line.
        if !has_content && columns > prefix {
            let trimmed = text.trim_end();
            has_content = !trimmed.is_empty()
                && (trimmed.len() == text.len() || before + rendered_text_width(trimmed) > prefix);
        }
    }
    has_content
}

// A word or whitespace run may cross several differently styled spans. Keep
// a view of that span range, with byte bounds only on its two ends, instead
// of allocating a Vec and copying strings for every word and separator.
#[derive(Default)]
struct StyledRun<'a> {
    spans: &'a [Span<'static>],
    start: usize,
    end: usize,
    width: usize,
}

impl StyledRun<'_> {
    fn pieces(&self) -> impl Iterator<Item = (&str, Style)> {
        self.spans.iter().enumerate().filter_map(|(i, span)| {
            let start = if i == 0 { self.start } else { 0 };
            let end = if i + 1 == self.spans.len() {
                self.end
            } else {
                span.content.len()
            };
            let text = &span.content[start..end];
            (!text.is_empty()).then_some((text, span.style))
        })
    }

    fn append_to(&self, out: &mut Vec<Span<'static>>) {
        for (text, style) in self.pieces() {
            push_merged_span(out, text, style);
        }
    }
}

struct WrapToken<'a> {
    word: StyledRun<'a>,
    spaces: StyledRun<'a>,
}

/// Greedy wrapping consumes one token at a time. Only balanced wrapping needs
/// to collect them for its break search. Indentation is an empty first word
/// followed by the leading whitespace, including tabs and styled spaces.
fn tokenize_wrap_words<'a>(spans: &'a [Span<'static>]) -> impl Iterator<Item = WrapToken<'a>> {
    let mut chars = spans
        .iter()
        .enumerate()
        .flat_map(|(index, span)| {
            span.content
                .char_indices()
                .map(move |(byte, ch)| (index, byte, ch))
        })
        .peekable();
    let mut take_run = move |whitespace| {
        let Some((first, start, first_ch)) =
            chars.next_if(|(_, _, ch)| ch.is_whitespace() == whitespace)
        else {
            // Leading whitespace has no preceding word, and the last word
            // need not have a trailing separator.
            return StyledRun::default();
        };
        let mut last = first;
        let mut end = start + first_ch.len_utf8();
        while let Some((index, byte, ch)) =
            chars.next_if(|(_, _, ch)| ch.is_whitespace() == whitespace)
        {
            last = index;
            end = byte + ch.len_utf8();
        }
        let mut run = StyledRun {
            spans: &spans[first..=last],
            start,
            end,
            width: 0,
        };
        run.width = run
            .pieces()
            .map(|(text, _)| rendered_text_width(text))
            .sum();
        run
    };
    std::iter::from_fn(move || {
        let word = take_run(false);
        let spaces = take_run(true);
        (!word.spans.is_empty() || !spaces.spans.is_empty()).then_some(WrapToken { word, spaces })
    })
}

fn wrap_line_balanced(line: &Line<'static>, width: usize) -> Option<Vec<Line<'static>>> {
    let alignment = line.alignment?;
    if alignment == Alignment::Left {
        return None;
    }

    let flat_text: String = line
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect();
    if UnicodeWidthStr::width(flat_text.as_str()) <= width || !flat_text.contains(' ') {
        return None;
    }
    if flat_text.starts_with(char::is_whitespace)
        || flat_text.ends_with(char::is_whitespace)
        || flat_text.contains("  ")
        || flat_text.contains('\t')
    {
        return None;
    }

    let tokens: Vec<_> = tokenize_wrap_words(&line.spans).collect();
    if tokens.len() < 3 || tokens.iter().any(|token| token.word.width > width) {
        return None;
    }

    let (breaks, line_count) = balanced_wrap_breaks(&tokens, width)?;
    if line_count <= 1 {
        return None;
    }

    let mut result = Vec::with_capacity(line_count);
    let mut start = 0usize;
    while start < tokens.len() {
        let end = breaks[start];
        if end <= start {
            return None;
        }
        let spans = build_balanced_line_spans(&tokens[start..end]);
        result.push(Line::from(spans).alignment(alignment));
        start = end;
    }
    Some(result)
}

/// Append text, extending the previous span when its style matches. Wrapping
/// splits text into word and space tokens; emitting one span per token made
/// wrapped prose and diff rows cost ~56 bytes of span struct per word.
fn push_merged_span(spans: &mut Vec<Span<'static>>, text: &str, style: Style) {
    if let Some(last) = spans.last_mut()
        && last.style == style
    {
        last.content.to_mut().push_str(text);
        return;
    }
    spans.push(Span::styled(text.to_string(), style));
}

fn balanced_wrap_breaks(tokens: &[WrapToken<'_>], width: usize) -> Option<(Vec<usize>, usize)> {
    let n = tokens.len();
    let mut dp = vec![usize::MAX; n + 1];
    let mut breaks = vec![0usize; n];
    let mut line_counts = vec![usize::MAX; n + 1];
    dp[n] = 0;
    line_counts[n] = 0;

    for start in (0..n).rev() {
        let mut line_width = 0usize;
        for end in start..n {
            if end == start {
                line_width = tokens[end].word.width;
            } else {
                line_width = line_width
                    .saturating_add(tokens[end - 1].spaces.width)
                    .saturating_add(tokens[end].word.width);
            }

            if line_width > width {
                break;
            }

            if dp[end + 1] == usize::MAX {
                continue;
            }

            let slack = width - line_width;
            let cost = slack.saturating_mul(slack).saturating_add(dp[end + 1]);
            let lines_used = 1usize.saturating_add(line_counts[end + 1]);

            let should_replace = cost < dp[start]
                || (cost == dp[start] && lines_used < line_counts[start])
                || (cost == dp[start]
                    && lines_used == line_counts[start]
                    && line_width < line_width_for_break(tokens, start, breaks[start]));

            if should_replace {
                dp[start] = cost;
                breaks[start] = end + 1;
                line_counts[start] = lines_used;
            }
        }
    }

    if dp[0] == usize::MAX {
        None
    } else {
        Some((breaks, line_counts[0]))
    }
}

fn line_width_for_break(tokens: &[WrapToken<'_>], start: usize, end: usize) -> usize {
    if end <= start {
        return usize::MAX;
    }
    let mut width = 0usize;
    for idx in start..end {
        if idx > start {
            width = width.saturating_add(tokens[idx - 1].spaces.width);
        }
        width = width.saturating_add(tokens[idx].word.width);
    }
    width
}

fn build_balanced_line_spans(tokens: &[WrapToken<'_>]) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    for (idx, token) in tokens.iter().enumerate() {
        token.word.append_to(&mut spans);
        if idx + 1 < tokens.len() {
            token.spaces.append_to(&mut spans);
        }
    }
    spans
}

pub fn wrap_lines(
    lines: Vec<Line<'static>>,
    width: usize,
    repeated_gutter_prefix: impl Fn(&Line<'static>) -> Option<(Vec<Span<'static>>, usize)> + Copy,
) -> Vec<Line<'static>> {
    lines
        .into_iter()
        .flat_map(|line| wrap_line(line, width, repeated_gutter_prefix))
        .collect()
}

pub fn progress_bar(progress: f32, width: usize) -> String {
    let filled = (progress * width as f32) as usize;
    let empty = width.saturating_sub(filled);

    std::iter::repeat_n('█', filled)
        .chain(std::iter::repeat_n('░', empty))
        .collect()
}

pub fn progress_line(label: &str, progress: f32, width: usize) -> Line<'static> {
    let bar = progress_bar(progress, width.saturating_sub(label.len() + 3));
    let pct = (progress * 100.0) as u8;

    Line::from(vec![
        Span::styled(label.to_string(), Style::default().dim()),
        Span::raw(" "),
        Span::styled(bar, Style::default().fg(rgb(129, 199, 132))),
        Span::styled(format!(" {}%", pct), Style::default().dim()),
    ])
}
