use super::*;
use std::borrow::Cow;

pub(super) fn line_plain_text(line: &Line<'_>) -> String {
    line.spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect()
}

pub fn extract_copy_targets_from_rendered_lines(lines: &[Line<'static>]) -> Vec<RawCopyTarget> {
    extract_copy_targets_from_rendered_lines_with_source(None, lines)
}

pub fn extract_copy_targets_from_markdown(
    markdown: &str,
    lines: &[Line<'static>],
) -> Vec<RawCopyTarget> {
    extract_copy_targets_from_rendered_lines_with_source(Some(markdown), lines)
}

fn extract_copy_targets_from_rendered_lines_with_source(
    markdown_source: Option<&str>,
    lines: &[Line<'static>],
) -> Vec<RawCopyTarget> {
    let markdown_source = markdown_source.filter(|source| source.contains('\t'));
    let mut raw_code_blocks: Option<Vec<(Option<String>, String)>> = None;
    let mut raw_code_block_cursor = 0usize;
    let mut targets = Vec::new();

    let mut idx = 0usize;
    while idx < lines.len() {
        let text = line_plain_text(&lines[idx]);
        let trimmed = text.trim_start();
        // Successful LaTeX image renders emit a dim `math` label followed by an
        // image placeholder. The source is kept in a bounded hash registry so
        // both the inline badge and semantic text selection can recover the
        // original markup instead of copying an opaque image marker.
        if trimmed == "math"
            && let Some(marker) = lines.get(idx + 1)
            && let Some(source) = latex_image::copy_source_for_placeholder(marker)
        {
            let rows = mermaid::parse_inline_image_placeholder(marker)
                .map(|(_, rows, _)| rows as usize)
                .unwrap_or(1)
                .max(1);
            let end = (idx + 1 + rows).min(lines.len());
            targets.push(RawCopyTarget {
                kind: CopyTargetKind::Math {
                    display: source.display,
                },
                content: latex_image::copy_text(&source),
                start_raw_line: idx,
                end_raw_line: end,
                badge_raw_line: idx,
            });
            idx = end;
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("┌─ ") {
            let label = rest.trim();
            let language = if label.is_empty() || label == "code" {
                None
            } else {
                Some(label.to_string())
            };
            let start = idx;
            let badge_line = idx;
            idx += 1;
            let mut content_lines = Vec::new();
            while idx < lines.len() {
                let line_text = line_plain_text(&lines[idx]);
                let line_trimmed = line_text.trim_start();
                if line_trimmed.starts_with("└─") {
                    idx += 1;
                    break;
                }
                if let Some(code) = line_trimmed.strip_prefix("│ ") {
                    content_lines.push(code.to_string());
                }
                idx += 1;
            }
            // Unicode display-math frames copy their LaTeX source, not the
            // terminal approximation that is drawn.
            if label == "math"
                && let Some(source) = math_copy::display_math_source(&content_lines)
            {
                targets.push(RawCopyTarget {
                    kind: CopyTargetKind::Math { display: true },
                    content: format!("$$\n{source}\n$$"),
                    start_raw_line: start,
                    end_raw_line: idx,
                    badge_raw_line: badge_line,
                });
                continue;
            }
            let content = if let Some(source) = markdown_source {
                let blocks = raw_code_blocks.get_or_insert_with(|| markdown_code_blocks(source));
                code_block_copy_content(
                    blocks,
                    &mut raw_code_block_cursor,
                    language.as_deref(),
                    &content_lines,
                )
                .unwrap_or_else(|| content_lines.join("\n"))
            } else {
                content_lines.join("\n")
            };
            targets.push(RawCopyTarget {
                kind: CopyTargetKind::CodeBlock { language },
                content,
                start_raw_line: start,
                end_raw_line: idx,
                badge_raw_line: badge_line,
            });
            continue;
        }
        // Blockquote lines render flush-left with a `│ ` gutter (repeated when
        // nested). Code/math frame bodies also use the gutter, but those are
        // consumed by the `┌─` frame branch above, so any gutter line reached
        // here belongs to a blockquote.
        if is_blockquote_gutter_line(&text) {
            let start = idx;
            let mut content_lines = Vec::new();
            while idx < lines.len() {
                let line_text = line_plain_text(&lines[idx]);
                if is_blockquote_gutter_line(&line_text) {
                    content_lines.push(strip_blockquote_gutter(&line_text).to_string());
                    idx += 1;
                    continue;
                }
                // Nested quotes (and multi-paragraph quotes) render a blank
                // separator line between gutter runs. Bridge blank lines when
                // the run resumes with another gutter line so the whole quote
                // gets a single badge.
                if line_text.trim().is_empty() {
                    let mut probe = idx + 1;
                    while probe < lines.len() && line_plain_text(&lines[probe]).trim().is_empty() {
                        probe += 1;
                    }
                    if probe < lines.len()
                        && is_blockquote_gutter_line(&line_plain_text(&lines[probe]))
                    {
                        for _ in idx..probe {
                            content_lines.push(String::new());
                        }
                        idx = probe;
                        continue;
                    }
                }
                break;
            }
            targets.push(RawCopyTarget {
                kind: CopyTargetKind::Blockquote,
                content: content_lines.join("\n"),
                start_raw_line: start,
                end_raw_line: idx,
                badge_raw_line: start,
            });
            continue;
        }
        idx += 1;
    }

    targets
}

fn normalize_code_language(language: Option<&str>) -> Option<&str> {
    language.filter(|language| !language.is_empty() && *language != "code")
}

fn code_block_copy_content(
    blocks: &[(Option<String>, String)],
    cursor: &mut usize,
    language: Option<&str>,
    displayed_lines: &[String],
) -> Option<String> {
    let expected_language = normalize_code_language(language);
    let start = *cursor;
    while *cursor < blocks.len() {
        let (block_language, block_content) = &blocks[*cursor];
        *cursor += 1;
        if normalize_code_language(block_language.as_deref()) != expected_language {
            continue;
        }
        let raw_lines: Vec<Cow<'_, str>> =
            block_content.lines().map(expand_tabs_for_display).collect();
        if raw_lines.len() == displayed_lines.len()
            && raw_lines
                .iter()
                .zip(displayed_lines)
                .all(|(raw, displayed)| raw.as_ref() == displayed)
        {
            return Some(block_content.lines().collect::<Vec<_>>().join("\n"));
        }
    }
    *cursor = start;
    None
}

fn markdown_code_blocks(source: &str) -> Vec<(Option<String>, String)> {
    let mut options = Options::empty();
    options.insert(Options::ENABLE_TABLES);
    options.insert(Options::ENABLE_MATH);
    options.insert(Options::ENABLE_STRIKETHROUGH);
    options.insert(Options::ENABLE_TASKLISTS);
    options.insert(Options::ENABLE_FOOTNOTES);
    options.insert(Options::ENABLE_GFM);
    options.insert(Options::ENABLE_DEFINITION_LIST);
    options.insert(Options::ENABLE_SMART_PUNCTUATION);

    let mut blocks = Vec::new();
    let mut current: Option<(Option<String>, String)> = None;
    for event in Parser::new_ext(source, options) {
        match event {
            Event::Start(Tag::CodeBlock(kind)) => {
                let language = match kind {
                    CodeBlockKind::Fenced(language) if !language.is_empty() => {
                        Some(language.to_string())
                    }
                    _ => None,
                };
                current = Some((language, String::new()));
            }
            Event::Text(text) => {
                if let Some((_, content)) = current.as_mut() {
                    content.push_str(&text);
                }
            }
            Event::End(TagEnd::CodeBlock) => {
                if let Some(block) = current.take() {
                    blocks.push(block);
                }
            }
            _ => {}
        }
    }
    blocks
}

/// A rendered blockquote line starts (without indentation) with the `│ `
/// gutter or is a bare `│` continuation. Table rows use ` │ ` separators
/// mid-line and pad the first cell, so requiring a flush-left gutter avoids
/// misclassifying them.
fn is_blockquote_gutter_line(text: &str) -> bool {
    text.starts_with("│ ") || text.trim_end() == "│"
}

/// Strip every leading `│ ` gutter level (nested quotes repeat it) from a
/// rendered blockquote line.
fn strip_blockquote_gutter(text: &str) -> &str {
    let mut rest = text;
    loop {
        if let Some(next) = rest.strip_prefix("│ ") {
            rest = next;
        } else if rest.trim_end() == "│" {
            return "";
        } else {
            return rest;
        }
    }
}

/// Render a table as ASCII-style lines, honouring the delimiter row's
/// per-column alignment.
///
/// `max_width` bounds the whole table. `alignments` may be empty, in which case
/// every column is left-aligned: a right-aligned numeric column that renders
/// left-aligned misreads what the author wrote, and the alignment is the one
/// piece of table structure a front-end cannot recover from the cells alone.
pub(super) fn render_table_aligned(
    rows: &[Vec<String>],
    max_width: Option<usize>,
    alignments: &[jcode_render_core::Alignment],
) -> Vec<Line<'static>> {
    if rows.is_empty() {
        return vec![];
    }

    let mut lines = Vec::new();

    // Calculate column widths
    let num_cols = rows.iter().map(|r| r.len()).max().unwrap_or(0);
    let mut col_widths: Vec<usize> = vec![0; num_cols];

    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            if i < col_widths.len() {
                col_widths[i] = col_widths[i].max(UnicodeWidthStr::width(cell.as_str()));
            }
        }
    }

    // Apply max width constraint if specified
    if let Some(max_w) = max_width {
        // Account for separators: " │ " = 3 chars between each column
        let separator_space = if num_cols > 1 { (num_cols - 1) * 3 } else { 0 };
        let available = max_w.saturating_sub(separator_space);

        if available > 0 && num_cols > 0 {
            let total_width: usize = col_widths.iter().sum();
            if total_width > available {
                let min_col_width = (available / num_cols).clamp(1, 5);
                for width in &mut col_widths {
                    *width = (*width).max(min_col_width);
                }

                while col_widths.iter().sum::<usize>() > available {
                    if let Some((idx, _)) = col_widths
                        .iter()
                        .enumerate()
                        .filter(|(_, width)| **width > min_col_width)
                        .max_by_key(|(_, width)| **width)
                    {
                        col_widths[idx] -= 1;
                    } else {
                        break;
                    }
                }
            }
        }
    }

    // Render each row. Cells that exceed their allocated column width are
    // wrapped into multiple physical lines instead of being truncated, so table
    // output remains bounded to the terminal width without hiding content.
    for (row_idx, row) in rows.iter().enumerate() {
        let wrapped_cells: Vec<Vec<String>> = row
            .iter()
            .enumerate()
            .map(|(i, cell)| {
                let col_width = col_widths
                    .get(i)
                    .copied()
                    .unwrap_or_else(|| UnicodeWidthStr::width(cell.as_str()));
                wrap_table_cell(cell, col_width)
            })
            .collect();
        let physical_rows = wrapped_cells
            .iter()
            .map(|cell_lines| cell_lines.len())
            .max()
            .unwrap_or(1);

        for physical_idx in 0..physical_rows {
            let mut spans: Vec<Span<'static>> = Vec::new();

            for (i, cell_lines) in wrapped_cells.iter().enumerate() {
                let display_text = cell_lines
                    .get(physical_idx)
                    .map(String::as_str)
                    .unwrap_or("");
                let col_width = col_widths
                    .get(i)
                    .copied()
                    .unwrap_or_else(|| UnicodeWidthStr::width(display_text));
                let text_width = UnicodeWidthStr::width(display_text);
                let pad = col_width.saturating_sub(text_width);
                let padded = match alignments.get(i).copied().unwrap_or_default() {
                    jcode_render_core::Alignment::Left => {
                        format!("{}{}", display_text, " ".repeat(pad))
                    }
                    jcode_render_core::Alignment::Right => {
                        format!("{}{}", " ".repeat(pad), display_text)
                    }
                    jcode_render_core::Alignment::Center => {
                        let left = pad / 2;
                        format!(
                            "{}{}{}",
                            " ".repeat(left),
                            display_text,
                            " ".repeat(pad - left)
                        )
                    }
                };

                // Header row gets bold styling
                let style = if row_idx == 0 {
                    Style::default().fg(bold_color()).bold()
                } else {
                    Style::default().fg(text_color())
                };

                if i > 0 {
                    spans.push(Span::styled(" │ ", Style::default().fg(table_color())));
                }
                spans.push(Span::styled(padded, style));
            }

            lines.push(Line::from(spans).left_aligned());
        }

        // Add separator after header row
        if row_idx == 0 {
            let separator: String = col_widths
                .iter()
                .map(|&w| "─".repeat(w))
                .collect::<Vec<_>>()
                .join("─┼─");
            lines.push(
                Line::from(Span::styled(separator, Style::default().fg(table_color())))
                    .left_aligned(),
            );
        }
    }

    lines
}

fn wrap_table_cell(cell: &str, width: usize) -> Vec<String> {
    if width == 0 || cell.is_empty() {
        return vec![String::new()];
    }

    let mut lines = Vec::new();
    let mut current = String::new();
    let mut current_width = 0usize;

    for word in cell.split(' ') {
        let word_width = UnicodeWidthStr::width(word);
        let space_width = usize::from(!current.is_empty());

        if !current.is_empty() && current_width + space_width + word_width <= width {
            current.push(' ');
            current.push_str(word);
            current_width += space_width + word_width;
            continue;
        }

        if !current.is_empty() {
            lines.push(std::mem::take(&mut current));
            current_width = 0;
        }

        if word_width <= width {
            current.push_str(word);
            current_width = word_width;
        } else {
            for chunk in wrap_long_table_word(word, width) {
                if UnicodeWidthStr::width(chunk.as_str()) == width {
                    lines.push(chunk);
                } else {
                    current = chunk;
                    current_width = UnicodeWidthStr::width(current.as_str());
                }
            }
        }
    }

    if !current.is_empty() || lines.is_empty() {
        lines.push(current);
    }

    lines
}

fn wrap_long_table_word(word: &str, width: usize) -> Vec<String> {
    let mut chunks = Vec::new();
    let mut current = String::new();
    let mut current_width = 0usize;

    for ch in word.chars() {
        let ch_width = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if current_width + ch_width > width && !current.is_empty() {
            chunks.push(std::mem::take(&mut current));
            current_width = 0;
        }
        current.push(ch);
        current_width += ch_width;
    }

    if !current.is_empty() {
        chunks.push(current);
    }

    chunks
}

/// Render a table with a specific max width constraint
pub fn render_table_with_width(rows: &[Vec<String>], max_width: usize) -> Vec<Line<'static>> {
    render_table_aligned(rows, Some(max_width), &[])
}

/// Return the diagram or its pending placeholder. A completed error (including
/// unsupported diagram types) leaves the original code block for the caller.
pub(super) fn mermaid_block_lines(
    code: &str,
    max_width: Option<usize>,
    stream_sequence: Option<u64>,
) -> Option<Vec<Line<'static>>> {
    let terminal_width = match max_width.map(u16::try_from) {
        Some(Ok(width)) => Some(width),
        // An unbounded layout width is not a terminal size. Let the renderer
        // choose its usual dimensions instead of truncating the hint.
        Some(Err(_)) | None => None,
    };
    let result = if let Some(sequence) = stream_sequence {
        mermaid::render_mermaid_deferred_with_stream_scope(code, terminal_width, sequence)
    } else if deferred_mermaid_render_context_enabled() {
        mermaid::render_mermaid_deferred_with_registration(
            code,
            terminal_width,
            mermaid_should_register_active(),
        )
    } else if mermaid_should_register_active() {
        Some(mermaid::render_mermaid_sized(code, terminal_width))
    } else {
        Some(mermaid::render_mermaid_untracked(code, terminal_width))
    };

    match result {
        Some(
            image @ mermaid::RenderResult::Image {
                hash,
                width,
                height,
                ..
            },
        ) => {
            if stream_sequence.is_some() {
                mermaid::set_streaming_preview_diagram(hash, width, height, None);
            }
            Some(mermaid::result_to_lines(image, max_width))
        }
        Some(mermaid::RenderResult::Error(_)) => None,
        None => Some(vec![mermaid_sidebar_placeholder(
            MERMAID_PENDING_PLACEHOLDER_TEXT,
        )]),
    }
}

/// Keep the frame recognized by `extract_copy_targets_from_rendered_lines` for
/// both highlighted code and lazy off-screen placeholders.
pub(super) fn push_code_frame(
    lines: &mut Vec<Line<'static>>,
    lang: Option<&str>,
    body: Vec<Line<'static>>,
) {
    let dim = Style::default().fg(md_dim_color());
    lines.push(Line::from(Span::styled(format!("┌─ {} ", lang.unwrap_or("")), dim)).left_aligned());
    for line in body {
        let mut spans = vec![Span::styled("│ ", dim)];
        spans.extend(line.spans);
        lines.push(Line::from(spans).left_aligned());
    }
    lines.push(Line::from(Span::styled("└─", dim)).left_aligned());
}

/// Highlight a code block with syntax highlighting (cached)
/// This is the primary entry point for code highlighting - uses a cache
/// to avoid re-highlighting the same code multiple times during streaming.
pub(super) fn highlight_code_cached(code: &str, lang: Option<&str>) -> Vec<Line<'static>> {
    let hash = hash_code(code, lang);

    // Check cache first
    if let Ok(cache) = HIGHLIGHT_CACHE.lock()
        && let Some(lines) = cache.get(hash)
    {
        if let Ok(mut state) = MARKDOWN_DEBUG.lock() {
            state.stats.highlight_cache_hits += 1;
        }
        return lines;
    }

    // Cache miss - do the highlighting
    if let Ok(mut state) = MARKDOWN_DEBUG.lock() {
        state.stats.highlight_cache_misses += 1;
    }
    let lines = highlight_code(code, lang);

    // Store in cache
    if let Ok(mut cache) = HIGHLIGHT_CACHE.lock() {
        cache.insert(hash, lines.clone());
    }

    lines
}

/// Expand tabs to four-cell source-column stops for terminal rendering.
/// Lines without tabs are borrowed unchanged to avoid an allocation.
fn expand_tabs_for_display(line: &str) -> Cow<'_, str> {
    if !line.contains('\t') {
        return Cow::Borrowed(line);
    }

    let mut expanded = String::with_capacity(line.len() + 4);
    let mut column = 0usize;
    for (index, segment) in line.split('\t').enumerate() {
        if index > 0 {
            let spaces = 4 - (column % 4);
            for _ in 0..spaces {
                expanded.push(' ');
            }
            column += spaces;
        }
        expanded.push_str(segment);
        column += UnicodeWidthStr::width(segment);
    }
    Cow::Owned(expanded)
}

/// Highlight a code block with syntax highlighting
pub(super) fn highlight_code(code: &str, lang: Option<&str>) -> Vec<Line<'static>> {
    let mut lines = Vec::new();

    // Try to find syntax for the language
    let syntax = lang
        .and_then(|l| SYNTAX_SET.find_syntax_by_token(l))
        .unwrap_or_else(|| SYNTAX_SET.find_syntax_plain_text());

    let theme = &THEME_SET.themes["base16-ocean.dark"];
    let mut highlighter = HighlightLines::new(syntax, theme);

    for line in code.lines() {
        let expanded = expand_tabs_for_display(line);
        let highlighted = highlighter.highlight_line(&expanded, &SYNTAX_SET);

        match highlighted {
            Ok(ranges) => {
                lines.push(Line::from(syntect_ranges_to_spans(ranges)));
            }
            Err(_) => {
                // Fallback to plain text
                lines.push(Line::from(Span::styled(
                    expanded.as_ref().to_owned(),
                    Style::default().fg(code_fg()),
                )));
            }
        }
    }

    lines
}

/// Convert syntect ranges to spans, merging neighbours whose terminal style is
/// identical. Syntect emits one range per scope token, so code lines produced
/// ~3 bytes per span; each `Span` is ~56 bytes, which made span structs the
/// dominant cost (20 MB of 26 MB) of a long session's prepared body cache.
fn syntect_ranges_to_spans(ranges: Vec<(SynStyle, &str)>) -> Vec<Span<'static>> {
    let mut spans: Vec<Span<'static>> = Vec::with_capacity(ranges.len().min(8));
    for (style, text) in ranges {
        let style = syntect_to_ratatui_style(style);
        if let Some(last) = spans.last_mut() {
            // Whitespace shows no foreground colour, so a whitespace run can
            // join either neighbour when background and modifiers match.
            let same_ink = last.style.bg == style.bg
                && last.style.add_modifier == style.add_modifier
                && last.style.sub_modifier == style.sub_modifier
                && last.style.underline_color == style.underline_color;
            if last.style == style || (same_ink && text.trim().is_empty()) {
                last.content.to_mut().push_str(text);
                continue;
            }
            if same_ink && last.content.trim().is_empty() {
                last.content.to_mut().push_str(text);
                last.style = style;
                continue;
            }
        }
        spans.push(Span::styled(text.to_string(), style));
    }
    spans.shrink_to_fit();
    spans
}

/// Convert syntect style to ratatui style
fn syntect_to_ratatui_style(style: SynStyle) -> Style {
    let fg = rgb(style.foreground.r, style.foreground.g, style.foreground.b);
    Style::default().fg(fg)
}

/// Highlight a single line of code (for diff display)
/// Returns styled spans for the line, or None if highlighting fails
/// `ext` is the file extension (e.g., "rs", "py", "js")
pub fn highlight_line(code: &str, ext: Option<&str>) -> Vec<Span<'static>> {
    let syntax = ext
        .and_then(|e| SYNTAX_SET.find_syntax_by_extension(e))
        .or_else(|| ext.and_then(|e| SYNTAX_SET.find_syntax_by_token(e)))
        .unwrap_or_else(|| SYNTAX_SET.find_syntax_plain_text());

    let theme = &THEME_SET.themes["base16-ocean.dark"];
    let mut highlighter = HighlightLines::new(syntax, theme);

    match highlighter.highlight_line(code, &SYNTAX_SET) {
        Ok(ranges) => syntect_ranges_to_spans(ranges),
        Err(_) => {
            vec![Span::raw(code.to_string())]
        }
    }
}

/// Highlight a full file and return spans for specific line numbers (1-indexed)
/// Used for comparison logging with single-line approach
pub fn highlight_file_lines(
    content: &str,
    ext: Option<&str>,
    line_numbers: &[usize],
) -> Vec<(usize, Vec<Span<'static>>)> {
    let syntax = ext
        .and_then(|e| SYNTAX_SET.find_syntax_by_extension(e))
        .or_else(|| ext.and_then(|e| SYNTAX_SET.find_syntax_by_token(e)))
        .unwrap_or_else(|| SYNTAX_SET.find_syntax_plain_text());

    let theme = &THEME_SET.themes["base16-ocean.dark"];
    let mut highlighter = HighlightLines::new(syntax, theme);

    let mut results = Vec::new();
    let lines: Vec<&str> = content.lines().collect();

    for (i, line) in lines.iter().enumerate() {
        let line_num = i + 1; // 1-indexed
        if let Ok(ranges) = highlighter.highlight_line(line, &SYNTAX_SET)
            && line_numbers.contains(&line_num)
        {
            results.push((line_num, syntect_ranges_to_spans(ranges)));
        }
    }

    results
}

/// Placeholder for code blocks that are not visible
/// Used by lazy rendering to avoid highlighting off-screen code
pub(super) fn placeholder_code_block(code: &str, lang: Option<&str>) -> Vec<Line<'static>> {
    let line_count = code.lines().count();
    let lang_str = lang.unwrap_or("code");

    // Return placeholder lines that will be replaced when visible
    vec![Line::from(Span::styled(
        format!("  [{} block: {} lines]", lang_str, line_count),
        Style::default().fg(md_dim_color()).italic(),
    ))]
}

/// Check if two ranges overlap
pub(super) fn ranges_overlap(a: std::ops::Range<usize>, b: std::ops::Range<usize>) -> bool {
    a.start < b.end && b.start < a.end
}

#[cfg(test)]
mod lean_highlighting_tests {
    use super::*;

    #[test]
    fn lean_fences_and_file_lines_have_token_colors() {
        let code = "theorem identity (n : Nat) : n = n := by rfl";
        let block = highlight_code(code, Some("lean"));
        for spans in [&block[0].spans, &highlight_line(code, Some("lean"))] {
            assert_eq!(
                spans.iter().map(|s| s.content.as_ref()).collect::<String>(),
                code
            );
            assert!(spans.windows(2).any(|w| w[0].style.fg != w[1].style.fg));
        }
    }
}
