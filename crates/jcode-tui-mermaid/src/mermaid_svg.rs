use super::{
    DEFAULT_RENDER_HEIGHT, DEFAULT_RENDER_WIDTH, RENDER_SUPERSAMPLE, RENDER_WIDTH_BUCKET_CELLS,
    get_font_size,
};
#[cfg(feature = "renderer")]
use super::{RenderStageBreakdown, SVG_FONT_DB};
#[cfg(feature = "renderer")]
use std::path::Path;

/// Count nodes and edges in mermaid content (rough estimate)
pub(super) fn estimate_diagram_size(content: &str) -> (usize, usize) {
    let mut nodes = 0;
    let mut edges = 0;

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("%%") {
            continue;
        }
        if trimmed.contains("-->")
            || trimmed.contains("-.->")
            || trimmed.contains("==>")
            || trimmed.contains("---")
            || trimmed.contains("-.-")
        {
            edges += 1;
        }
        if (trimmed.contains('[') && trimmed.contains(']'))
            || (trimmed.contains('{') && trimmed.contains('}'))
            || (trimmed.contains('(') && trimmed.contains(')'))
        {
            nodes += 1;
        }
    }

    (nodes.max(2), edges.max(1))
}

/// Calculate optimal PNG dimensions based on terminal and diagram complexity
pub(super) fn calculate_render_size(
    node_count: usize,
    edge_count: usize,
    terminal_width: Option<u16>,
) -> (f64, f64) {
    let base_width = if let Some(term_width) = terminal_width {
        let font_width = get_font_size().map(|(w, _)| w).unwrap_or(8) as f64;
        let pixel_width = term_width as f64 * font_width;
        pixel_width.clamp(400.0, DEFAULT_RENDER_WIDTH as f64)
    } else {
        1200.0
    };

    let complexity = node_count + edge_count;
    let complexity_factor = match complexity {
        0..=5 => 0.6,
        6..=15 => 0.8,
        16..=30 => 1.0,
        _ => 1.1,
    };

    let raw_width = (base_width * complexity_factor * RENDER_SUPERSAMPLE)
        .clamp(400.0, DEFAULT_RENDER_WIDTH as f64);
    let width = normalize_render_target_width(raw_width) as f64;
    let height = (width * 0.75).clamp(300.0, DEFAULT_RENDER_HEIGHT as f64);

    (width, height)
}

pub(super) fn normalize_render_target_width(width: f64) -> u32 {
    let width = width.max(1.0).round() as u32;
    let font_width = get_font_size()
        .map(|(w, _)| u32::from(w))
        .unwrap_or(8)
        .max(1);
    let bucket = font_width
        .saturating_mul(RENDER_WIDTH_BUCKET_CELLS)
        .max(font_width);
    let rounded = ((width + (bucket / 2)) / bucket).saturating_mul(bucket);
    rounded.clamp(400, DEFAULT_RENDER_WIDTH)
}

// Form emits a light SVG with a page background. Match Mobile's dark ink
// palette when needed, but leave the terminal canvas transparent. Select
// shapes, not string literals: label text is never interpreted as markup.
#[cfg(feature = "renderer")]
const TERMINAL_STYLE: &str = r#"
    svg > rect { fill: none; }
    text { font-family: 'JetBrains Mono', 'SFMono-Regular', Menlo, Consolas,
                        'Liberation Mono', 'DejaVu Sans Mono', monospace; }
"#;

#[cfg(feature = "renderer")]
const DARK_STYLE: &str = r#"
    text { fill: #edf2f9; }
    polyline { stroke: #acbdd1; }
    marker path { fill: #acbdd1; }
    g[data-label] rect { fill: #101216; stroke: #425168; }
    g[data-node] rect { fill: #17283d; stroke: #81aee0; }
    g[data-node] polygon { fill: #3a2c16; stroke: #e3b96f; }
    g[data-node] rect[rx], circle { fill: #112f2c; stroke: #5dc7b7; }
"#;

/// Rasterize only the fixed Form writer's output, not user-supplied XML.
/// Form's SVG pixel dimensions are four times its logical viewBox. Fit the
/// natural page *before* allocating so even a very long label is bounded by
/// the terminal target and never letterboxed into a larger placeholder.
#[cfg(feature = "renderer")]
pub(super) fn write_form_png(
    svg: &str,
    output: &Path,
    target: (u32, u32),
    light: bool,
) -> anyhow::Result<RenderStageBreakdown> {
    use anyhow::Context;
    use resvg::tiny_skia::{Pixmap, Transform};
    use std::time::Instant;

    let start = Instant::now();
    let mut style = TERMINAL_STYLE.to_owned();
    if !light {
        style.push_str(DARK_STYLE);
    }
    let options = usvg::Options {
        fontdb: SVG_FONT_DB.clone(),
        style_sheet: Some(style),
        ..Default::default()
    };
    let tree = usvg::Tree::from_str(svg, &options)?;
    let size = tree.size();
    let bounds =
        usvg::Size::from_wh(target.0 as f32, target.1 as f32).context("invalid diagram size")?;
    let fitted = size.scale_to(bounds);
    let scale = fitted.width() / size.width();
    let fitted = fitted.to_int_size();
    let svg_ms = start.elapsed().as_secs_f32() * 1000.0;

    let start = Instant::now();
    let mut pixmap = Pixmap::new(fitted.width(), fitted.height())
        .context("failed to allocate diagram pixmap")?;
    resvg::render(
        &tree,
        Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    pixmap.save_png(output)?;
    Ok(RenderStageBreakdown {
        svg_ms,
        png_ms: start.elapsed().as_secs_f32() * 1000.0,
        measured_width: fitted.width(),
        measured_height: fitted.height(),
        viewbox_width: (size.width() / 4.0) as u32,
        viewbox_height: (size.height() / 4.0) as u32,
        ..Default::default()
    })
}
