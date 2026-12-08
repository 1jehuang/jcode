use super::*;

pub(super) fn latex_install_hint_line() -> Line<'static> {
    Line::from(vec![
        Span::styled("  ⓘ ", Style::default().fg(rgb(100, 100, 100))),
        Span::styled(
            LATEX_INSTALL_HINT_TEXT,
            Style::default()
                .fg(rgb(140, 170, 200))
                .add_modifier(Modifier::DIM | Modifier::ITALIC),
        ),
    ])
}

/// Push the install hint after a Unicode fallback when the TeX toolchain is
/// missing, at most once per render pass.
pub(super) fn push_latex_install_hint_if_needed(lines: &mut Vec<Line<'static>>, shown: &mut bool) {
    if !*shown && mermaid::image_protocol_available() && latex_image::toolchain_missing() {
        lines.push(latex_install_hint_line());
        *shown = true;
    }
}

pub(super) fn latex_image_lines(
    math: &str,
    display: bool,
    max_width: Option<usize>,
) -> Option<Vec<Line<'static>>> {
    if math.trim().is_empty() {
        return None;
    }
    if let Some(lines) = latex_image::render_handterm_native_latex(math, display, max_width) {
        return Some(lines);
    }
    match latex_image::render_latex_image(math, display, max_width) {
        latex_image::LatexImageOutcome::Ready(lines) => Some(lines),
        latex_image::LatexImageOutcome::Pending => Some(vec![mermaid_sidebar_placeholder(
            MATH_PENDING_PLACEHOLDER_TEXT,
        )]),
        latex_image::LatexImageOutcome::Failed(error) => {
            latex_image::report_error(&error);
            None
        }
    }
}
