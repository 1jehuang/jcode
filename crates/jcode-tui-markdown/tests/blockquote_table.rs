use jcode_tui_markdown::{render_markdown_lazy, render_markdown_with_width};

#[test]
fn table_rows_keep_blockquote_gutters_at_narrow_widths() {
    let ordinary = "| Name |\n| --- |\n| abcdefghij |";
    let quoted = "> | Name |\n> | --- |\n> | abcdefghij |";
    for (table, quote) in [
        (
            render_markdown_with_width(ordinary, Some(6)),
            render_markdown_with_width(quoted, Some(8)),
        ),
        (
            render_markdown_lazy(ordinary, Some(6), 0..100),
            render_markdown_lazy(quoted, Some(8), 0..100),
        ),
    ] {
        let table: Vec<_> = table.iter().map(ToString::to_string).collect();
        assert_eq!(
            table.iter().map(|line| line.trim_end()).collect::<Vec<_>>(),
            ["Name", "──────", "abcdef", "ghij"]
        );
        let expected: Vec<_> = table.iter().map(|row| format!("│ {row}")).collect();
        let actual: Vec<_> = quote.iter().map(ToString::to_string).collect();
        assert_eq!(actual, expected);
        assert!(quote.iter().all(|line| line.width() <= 8));
    }
}

#[test]
fn nested_quoted_table_keeps_every_chunk_of_a_mixed_width_cell() {
    let markdown = "> > | H |\n> > | --- |\n> > | ab漢cd |";
    for lines in [
        render_markdown_with_width(markdown, Some(7)),
        render_markdown_lazy(markdown, Some(7), 0..100),
    ] {
        let text: Vec<_> = lines.iter().map(ToString::to_string).collect();
        assert_eq!(
            text.iter().map(|line| line.trim_end()).collect::<Vec<_>>(),
            ["│ │ H", "│ │ ───", "│ │ ab", "│ │ 漢c", "│ │ d"]
        );
        assert!(lines.iter().all(|line| line.width() <= 7));
    }
}

#[test]
fn quoted_table_uses_compact_rows_when_columns_cannot_fit() {
    for (quote, width) in [("> ", 5), ("> ", 6), ("> > ", 4)] {
        let markdown =
            format!("{quote}| A | B |\n{quote}| --- | --- |\n{quote}| abcdefghij | klmnopqrst |");
        for lines in [
            render_markdown_with_width(&markdown, Some(width)),
            render_markdown_lazy(&markdown, Some(width), 0..100),
        ] {
            let mut cells = String::new();
            for line in lines {
                assert!(line.width() <= width, "{line:?}");
                let line = line.to_string();
                cells.push_str(line.strip_prefix("│ ").expect("quoted row has a gutter"));
            }
            assert_eq!(cells.replace([' ', '─'], ""), "A|Babcdefghij|klmnopqrst");
        }
    }
}
