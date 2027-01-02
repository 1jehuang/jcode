fn style_containing<'a>(
    spans: impl IntoIterator<Item = &'a ratatui::text::Span<'static>>,
    needle: &str,
) -> ratatui::style::Style {
    spans
        .into_iter()
        .find_map(|span| span.content.contains(needle).then_some(span.style))
        .unwrap_or_else(|| panic!("missing span containing {needle:?}"))
}

#[test]
fn full_file_highlighting_does_not_leak_go_line_comments() {
    let baseline = highlight_line("func main() {", Some("go"));
    let baseline_style = style_containing(&baseline, "func");
    let comment = highlight_line("// comment", Some("go"));
    let comment_style = style_containing(&comment, "comment");
    assert_ne!(
        baseline_style, comment_style,
        "Go keywords and comments should have distinct styles"
    );

    let highlighted = highlight_file_lines("// comment\nfunc main() {\n}\n", Some("go"), &[2]);
    assert_eq!(highlighted.len(), 1);
    assert_eq!(highlighted[0].0, 2);
    let func_style = style_containing(&highlighted[0].1, "func");
    assert_eq!(
        func_style, baseline_style,
        "a Go line comment must not color the following line"
    );
}

#[test]
fn c_block_comments_still_span_lines_without_newlines() {
    let highlighted = highlight_file_lines(
        "/* block\nstill comment */\nint x = 1;\n",
        Some("c"),
        &[1, 2, 3],
    );
    assert_eq!(highlighted.len(), 3);
    let comment_style = style_containing(&highlighted[0].1, "block");
    let still_style = style_containing(&highlighted[1].1, "still");
    let int_style = style_containing(&highlighted[2].1, "int");
    assert_eq!(
        comment_style, still_style,
        "C block comment state should persist across lines"
    );
    assert_ne!(
        comment_style, int_style,
        "code after a C block comment should not stay comment-colored"
    );
}

#[test]
fn fenced_go_code_block_does_not_leak_line_comments_and_expands_tabs() {
    let md = "```go\n// comment\nfunc main() {\n\tx := 1\n}\n```";
    let lines = render_markdown(md);
    let rendered = lines_to_string(&lines);
    assert!(
        !rendered.contains('\t'),
        "fenced code should not pass raw tabs to Ratatui: {rendered:?}"
    );
    let expected_indent = format!("│ {}x := 1", " ".repeat(4));
    assert!(
        lines
            .iter()
            .any(|line| line_to_string(line) == expected_indent),
        "expected four-column tab expansion: {rendered:?}"
    );

    let comment_style =
        style_containing(lines.iter().flat_map(|line| line.spans.iter()), "comment");
    let func_style = style_containing(lines.iter().flat_map(|line| line.spans.iter()), "func");
    assert_ne!(
        func_style, comment_style,
        "Go line comment color must not leak into following lines"
    );

    let baseline = render_markdown("```go\nfunc main() {}\n```");
    let baseline_style =
        style_containing(baseline.iter().flat_map(|line| line.spans.iter()), "func");
    assert_eq!(
        func_style, baseline_style,
        "code after a Go line comment should keep keyword highlighting"
    );
}

#[test]
fn fenced_code_block_expands_tabs_using_unicode_display_columns() {
    let lines = render_markdown("```text\n\talpha\n你\tbeta\n```");
    let rendered = lines_to_string(&lines);
    assert!(
        !rendered.contains('\t'),
        "fenced code should not pass raw tabs to Ratatui: {rendered:?}"
    );
    assert!(
        lines
            .iter()
            .any(|line| line_to_string(line) == format!("│ {}alpha", " ".repeat(4))),
        "leading tab should expand to a four-column stop: {rendered:?}"
    );
    assert!(
        lines
            .iter()
            .any(|line| line_to_string(line) == format!("│ 你{}beta", " ".repeat(2))),
        "tab after a wide character should stop at the next four-column boundary: {rendered:?}"
    );
}

#[test]
fn fenced_code_block_uses_terminal_width_for_joined_emoji_tab_stops() {
    let family = "👨‍👩‍👧‍👦";
    let lines = render_markdown(&format!("```text\n{family}\tbeta\n```"));
    let rendered = lines_to_string(&lines);
    assert!(
        !rendered.contains('\t'),
        "fenced code should not pass raw tabs to Ratatui: {rendered:?}"
    );
    let expected = format!("│ {family}{}beta", " ".repeat(2));
    assert!(
        lines.iter().any(|line| line_to_string(line) == expected),
        "joined emoji should occupy two terminal cells: {rendered:?}"
    );
}

#[test]
fn code_block_copy_preserves_original_tabs() {
    let markdown = "```makefile\nall:\n\techo one\n```\n\n```makefile\nall:\n\techo two\n```";
    let lines = render_markdown(markdown);
    let rendered = lines_to_string(&lines);
    assert!(
        lines
            .iter()
            .any(|line| line_to_string(line) == format!("│ {}echo one", " ".repeat(4))),
        "display should expand tabs: {rendered:?}"
    );
    assert!(
        !rendered.contains('\t'),
        "display should not pass raw tabs to Ratatui: {rendered:?}"
    );

    let targets = extract_copy_targets_from_markdown(markdown, &lines);
    assert_eq!(targets.len(), 2);
    assert_eq!(targets[0].content, "all:\n\techo one");
    assert_eq!(targets[1].content, "all:\n\techo two");
}
