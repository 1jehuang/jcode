//! Decode just the fixed DiagramRender writer, not user-supplied SVG.

use roxmltree::{Document, Node, ParsingOptions};

/// A complete diagram in viewBox units, with the origin at the top left.
/// Node and edge indices are Form's zero-based `data-node` and `data-edge` IDs.
#[derive(Clone, Debug, PartialEq)]
pub struct Scene {
    pub width: f32,
    pub height: f32,
    pub nodes: Vec<Label>,
    pub edges: Vec<Edge>,
}

/// A node or edge caption with its enclosing shape and unescaped plain text.
#[derive(Clone, Debug, PartialEq)]
pub struct Label {
    pub center: Point,
    pub width: f32,
    pub height: f32,
    pub shape: Shape,
    pub text: String,
}

/// The complete routed polyline, in order from `nodes[from]` to `nodes[to]`.
#[derive(Clone, Debug, PartialEq)]
pub struct Edge {
    pub from: usize,
    pub to: usize,
    pub points: Vec<Point>,
    pub start_arrow: bool,
    pub end_arrow: bool,
    pub dashed: bool,
    pub thick: bool,
    pub label: Option<Label>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Shape {
    Rect { radius: f32 },
    Circle,
    Diamond,
}

/// Run the same bounded filter as [`crate::render`] on a worker. Keep the
/// original source if rendering or decoding the complete scene fails.
pub fn layout(source: &str) -> Option<Scene> {
    let bytes = crate::render(source)?;
    decode(std::str::from_utf8(&bytes).ok()?)
}

const SVG: &str = "http://www.w3.org/2000/svg";
const ARROW: &str = "url(#form-grid-head)";
// The only non-scene elements emitted by the pinned writer. Never interpret
// arbitrary marker paths, backgrounds, fonts or transforms.
const FRAME: &str = r##" role="img" font-family="ui-monospace, SFMono-Regular, Menlo, Consolas, 'Liberation Mono', monospace" font-size="3.5" font-weight="600" fill="#18324e" stroke-width=".42" stroke-linejoin="round" text-anchor="middle" xml:space="preserve">
<defs><marker id="form-grid-head" markerUnits="userSpaceOnUse" markerWidth="2.8" markerHeight="2.4" viewBox="0 0 2.8 2.4" refX="2.8" refY="1.2" orient="auto-start-reverse"><path d="M0 0L2.8 1.2 0 2.4 .48 1.2Z" fill="#344966"/></marker></defs>
<rect width="100%" height="100%" fill="#fff"/>
"##;

fn decode(svg: &str) -> Option<Scene> {
    if svg.len() > crate::MAX_OUTPUT {
        return None;
    }
    let options = ParsingOptions {
        nodes_limit: 2048,
        ..Default::default()
    };
    let doc = Document::parse_with_options(svg, options).ok()?;
    let root = doc.root_element();
    let (w, h) = root
        .attribute("viewBox")?
        .strip_prefix("0 0 ")?
        .split_once(' ')?;
    let (width, height) = (unit(w)?, unit(h)?);
    let prefix = format!(
        r#"<svg xmlns="{SVG}" width="{}" height="{}" viewBox="0 0 {width} {height}"{FRAME}"#,
        width * 4.,
        height * 4.
    );
    if width == 0. || height == 0. || !svg.starts_with(&prefix) || !svg.ends_with("</svg>\n") {
        return None;
    }
    let mut nodes = Vec::new();
    let mut edges = Vec::new();
    let mut next_label = 0;
    // FRAME already accounts for the defs and background rect.
    for group in root
        .children()
        .filter(|n| !(n.is_text() && n.text() == Some("\n")))
        .skip(2)
    {
        if !group.has_tag_name((SVG, "g")) {
            return None;
        }
        match attrs(group)?.as_slice() {
            [("data-edge", id), ("data-from", from), ("data-to", to)]
                if nodes.is_empty() && next_label == 0 && index(id)? == edges.len() =>
            {
                let edge = route(group, index(from)?, index(to)?)?;
                if edge.points.iter().any(|p| p.x > width || p.y > height) {
                    return None;
                }
                edges.push(edge);
            }
            [
                ("data-label", id),
                ("fill", "#405978"),
                ("font-weight", "500"),
            ] if nodes.is_empty() => {
                let id = index(id)?;
                let edge = edges.get_mut(id)?;
                let label = label(group, true, width, height)?;
                if id < next_label
                    || !edge
                        .points
                        .windows(2)
                        .any(|leg| label.center.on(leg[0], leg[1]))
                {
                    return None;
                }
                edge.label = Some(label);
                next_label = id + 1;
            }
            [("data-node", id)] if index(id)? == nodes.len() => {
                nodes.push(label(group, false, width, height)?);
            }
            _ => return None,
        }
    }
    for edge in &edges {
        if !nodes.get(edge.from)?.port(*edge.points.first()?)
            || !nodes.get(edge.to)?.port(*edge.points.last()?)
        {
            return None;
        }
    }
    (!nodes.is_empty()).then_some(Scene {
        width,
        height,
        nodes,
        edges,
    })
}

// Match the writer's ordered attributes exactly, including the paint variants.
fn attrs<'a>(node: Node<'a, '_>) -> Option<Vec<(&'a str, &'a str)>> {
    if node.tag_name().namespace() != Some(SVG) {
        return None;
    }
    node.attributes()
        .map(|a| a.namespace().is_none().then_some((a.name(), a.value())))
        .collect()
}

// Form emits natural grid coordinates. A small integer bound keeps all
// geometry exact in f32 and excludes infinities, NaNs and negative values.
fn natural(s: &str) -> Option<u16> {
    if s.starts_with('+') || (s.starts_with('0') && s.len() != 1) {
        return None;
    }
    s.parse().ok()
}

fn unit(s: &str) -> Option<f32> {
    natural(s).map(f32::from)
}

fn index(s: &str) -> Option<usize> {
    natural(s).map(usize::from)
}

fn points(s: &str) -> Option<Vec<Point>> {
    s.split(' ')
        .map(|pair| {
            let (x, y) = pair.split_once(',')?;
            Some(Point {
                x: unit(x)?,
                y: unit(y)?,
            })
        })
        .collect()
}

impl Point {
    fn on(self, a: Point, b: Point) -> bool {
        (a.x.min(b.x)..=a.x.max(b.x)).contains(&self.x)
            && (a.y.min(b.y)..=a.y.max(b.y)).contains(&self.y)
    }
}

impl Label {
    fn port(&self, p: Point) -> bool {
        let dx = (p.x - self.center.x).abs();
        let dy = (p.y - self.center.y).abs();
        let on_side = (dx == self.width / 2. && dy < self.height / 2.)
            || (dy == self.height / 2. && dx < self.width / 2.);
        on_side && (matches!(self.shape, Shape::Rect { .. }) || dx == 0. || dy == 0.)
    }
}

fn route(group: Node<'_, '_>, from: usize, to: usize) -> Option<Edge> {
    let line = group.first_child()?;
    if line.next_sibling().is_some() || !line.has_tag_name("polyline") || line.has_children() {
        return None;
    }
    let fields = attrs(line)?;
    let [
        ("points", path),
        ("fill", "none"),
        ("stroke", "#344966"),
        style @ ..,
    ] = fields.as_slice()
    else {
        return None;
    };
    let (start_arrow, end_arrow, dashed, thick) = match style {
        [] => (false, false, false, false),
        [("marker-end", ARROW)] => (false, true, false, false),
        [("stroke-dasharray", "1.7 1.1"), ("marker-end", ARROW)] => (false, true, true, false),
        [("stroke-width", ".8"), ("marker-end", ARROW)] => (false, true, false, true),
        [("marker-start", ARROW), ("marker-end", ARROW)] => (true, true, false, false),
        _ => return None,
    };
    let points = points(path)?;
    // A leg must change exactly one coordinate.
    if points.len() < 2
        || points
            .windows(2)
            .any(|p| (p[0].x == p[1].x) == (p[0].y == p[1].y))
    {
        return None;
    }
    Some(Edge {
        from,
        to,
        points,
        start_arrow,
        end_arrow,
        dashed,
        thick,
        label: None,
    })
}

fn label(group: Node<'_, '_>, caption: bool, w: f32, h: f32) -> Option<Label> {
    let outline = group.first_child()?;
    let text = outline.next_sibling()?;
    if outline.has_children()
        || text.next_sibling().is_some()
        || !text.has_tag_name("text")
        || text.children().count() != 1
    {
        return None;
    }
    let fields = attrs(text)?;
    let [
        ("x", x),
        ("y", y),
        ("textLength", len),
        ("lengthAdjust", "spacingAndGlyphs"),
        ("dominant-baseline", "central"),
    ] = fields.as_slice()
    else {
        return None;
    };
    let center = Point {
        x: unit(x)?,
        y: unit(y)?,
    };
    let text = text.text()?;
    let text_width = unit(len)?;
    let (width, height, shape) = geometry(outline, center, caption)?;
    if text.is_empty()
        || !text.bytes().all(|b| (32..=126).contains(&b))
        || text_width != 2. * text.len() as f32
        || width <= text_width
        || center.x < width / 2.
        || center.x + width / 2. > w
        || center.y < height / 2.
        || center.y + height / 2. > h
    {
        return None;
    }
    Some(Label {
        center,
        width,
        height,
        shape,
        text: text.to_owned(),
    })
}

fn geometry(outline: Node<'_, '_>, center: Point, caption: bool) -> Option<(f32, f32, Shape)> {
    match (outline.tag_name().name(), attrs(outline)?.as_slice()) {
        (
            "rect",
            [
                ("x", x),
                ("y", y),
                ("width", width),
                ("height", height),
                paint @ ..,
            ],
        ) => {
            let (width, height) = (unit(width)?, unit(height)?);
            if unit(x)? + width / 2. != center.x || unit(y)? + height / 2. != center.y {
                return None;
            }
            let radius = match (caption, paint) {
                (
                    false,
                    [
                        ("fill", "#edf5ff"),
                        ("stroke", "#5a89c4"),
                        ("stroke-linejoin", "miter"),
                    ],
                ) => 0.,
                (false, [("rx", r), ("fill", "#dcf7f0"), ("stroke", "#259483")])
                    if matches!(*r, "2" | "6") =>
                {
                    unit(r)?
                }
                (
                    true,
                    [
                        ("rx", "1.5"),
                        ("fill", "#fff"),
                        ("stroke", "#dae4ee"),
                        ("stroke-width", ".2"),
                    ],
                ) => 1.5,
                _ => return None,
            };
            let (min_width, expected_height) = if caption { (6., 6.) } else { (24., 12.) };
            if width < min_width || height != expected_height {
                return None;
            }
            Some((width, height, Shape::Rect { radius }))
        }
        (
            "circle",
            [
                ("cx", x),
                ("cy", y),
                ("r", r),
                ("fill", "#dcf7f0"),
                ("stroke", "#259483"),
            ],
        ) if !caption => {
            let diameter = 2. * unit(r)?;
            if unit(x)? != center.x || unit(y)? != center.y || diameter < 16. {
                return None;
            }
            Some((diameter, diameter, Shape::Circle))
        }
        ("polygon", [("points", path), ("fill", "#fff2ca"), ("stroke", "#ca8a31")]) if !caption => {
            let [top, right, bottom, left]: [Point; 4] = points(path)?.try_into().ok()?;
            if top.x != center.x
                || bottom.x != center.x
                || right.y != center.y
                || left.y != center.y
                || left.x + right.x != 2. * center.x
                || top.y + bottom.y != 2. * center.y
                || right.x - left.x < 28.
                || bottom.y - top.y != 20.
            {
                return None;
            }
            Some((right.x - left.x, bottom.y - top.y, Shape::Diamond))
        }
        _ => None,
    }
}

#[test]
fn unexpected_writer_output_rejects_the_whole_scene() {
    let fixture = include_str!("../tests/fixtures/retry.svg");
    assert!(decode(fixture).is_some());
    for (from, to) in [
        ("viewBox=\"0 0 124 44\"", "viewBox=\"0 0 0 44\""),
        ("data-node=\"2\"", "data-node=\"1\""),
        ("data-node=\"2\"", "data-node=\"+2\""),
        ("data-edge=\"1\"", "data-edge=\"0\""),
        ("data-from=\"0\"", "data-from=\"99\""),
        ("data-to=\"1\"", "data-to=\"2\""),
        ("data-label=\"1\"", "data-label=\"0\""),
        ("data-label=\"2\"", "data-label=\"1\""),
        ("32,22 48,22", "32,22"),
        ("32,22 48,22", "32,22 32,22 48,22"),
        ("32,22 48,22", "32,22 48,23"),
        ("32,22 48,22", "32,22 125,22 48,22"),
        ("32,22 48,22", "32,22 NaN,22 48,22"),
        ("62,12 76,22", "62,12 75,22"),
        ("width=\"24\"", "width=\"0\""),
        ("url(#form-grid-head)", "url(#other)"),
        ("<polyline ", "<polyline transform=\"scale(2)\" "),
        (">Ready?</text>", "><g/>Ready?</text>"),
        ("</svg>", "<image/></svg>"),
    ] {
        assert!(
            decode(&fixture.replacen(from, to, 1)).is_none(),
            "{from} to {to}"
        );
    }
}
