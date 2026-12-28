use anyhow::{Context, Result, ensure};
use cosmic_text::{
    Attrs, Buffer, Color, Family, FontSystem, Metrics, Shaping, Style, SwashCache, Weight,
};
use image::{Rgb, RgbImage};
use regex::Regex;
use serde::Deserialize;
use std::sync::LazyLock;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub type Ink = [u8; 3];
pub const BG: Ink = [14, 17, 23];
const FG: Ink = [222, 228, 238];
const CELL: u32 = 12;
const LINE: u32 = 28;
const PAD: u32 = 16;

pub fn mix(bg: Ink, fg: Ink, alpha: u8) -> Ink {
    let a = alpha as u32;
    std::array::from_fn(|i| ((bg[i] as u32 * (255 - a) + fg[i] as u32 * a) / 255) as u8)
}

pub fn rect(img: &mut RgbImage, x: u32, y: u32, w: u32, h: u32, color: Ink) {
    for row in y..(y + h).min(img.height()) {
        for col in x..(x + w).min(img.width()) {
            img.put_pixel(col, row, Rgb(color));
        }
    }
}

#[derive(Deserialize)]
struct Run(String, Option<Ink>, Option<Ink>, u16);
#[derive(Deserialize)]
pub struct Frame {
    width: u32,
    height: u32,
    rows: Vec<Vec<Run>>,
}

// Search the entire line, not individual runs: credentials may span style boundaries.
fn redact(row: &mut [Run]) -> Result<()> {
    static PRIVATE: LazyLock<Result<Regex, regex::Error>> = LazyLock::new(|| {
        Regex::new(concat!(
            r"[\w.%+-]+@[\w.…-]*|/(?:home|Users)/[\w.-]+|",
            r"sk-[\w-]{8,}|gh[pousr]_\w{8,}|AIza[\w-]{12,}|xox[baprs]-[\w-]{8,}|AKIA[0-9A-Z]{12,}"
        ))
    });
    let private = PRIVATE.as_ref().context("compile redaction pattern")?;
    let line: String = row.iter().map(|r| r.0.as_str()).collect();
    let mut offset = 0;
    let mut matches = private.find_iter(&line).peekable();
    for run in row {
        let mut clean = String::new();
        for g in run.0.graphemes(true) {
            while matches.peek().is_some_and(|m| m.end() <= offset) {
                matches.next();
            }
            offset += g.len();
            if matches.peek().is_some_and(|m| m.start() < offset) {
                clean.push_str(&"•".repeat(g.width()));
            } else {
                clean.push_str(g);
            }
        }
        run.0 = clean;
    }
    Ok(())
}

impl Frame {
    pub fn plain(text: &str) -> Result<Self> {
        let ansi = Regex::new(r"\x1b\[[0-9;?]*[ -/]*[@-~]").context("compile ANSI pattern")?;
        let text = ansi.replace_all(text, "");
        let width = text.lines().map(|l| l.width()).max().unwrap_or(0).max(1) as u32;
        let rows: Vec<_> = text
            .lines()
            .map(|l| vec![Run(l.into(), None, None, 0)])
            .collect();
        Ok(Self {
            width,
            height: rows.len() as u32,
            rows,
        })
    }
    fn crop(&mut self, spec: &str) -> Result<()> {
        let (a, b) = spec
            .split_once(':')
            .context("Expected start:end row range")?;
        let start = if a.is_empty() { 0 } else { a.parse()? };
        let end = if b.is_empty() {
            self.rows.len()
        } else {
            b.parse::<usize>()?.min(self.rows.len())
        };
        ensure!(start < end, "Empty row range: {spec}");
        self.rows.truncate(end);
        self.rows.drain(..start);
        self.height = self.rows.len() as u32;
        Ok(())
    }
}

pub struct Renderer {
    fonts: FontSystem,
    cache: SwashCache,
}
impl Renderer {
    pub fn new() -> Result<Self> {
        let fonts = FontSystem::new();
        ensure!(
            fonts.db().faces().next().is_some(),
            "Install a system font such as DejaVu Sans Mono"
        );
        Ok(Self {
            fonts,
            cache: SwashCache::new(),
        })
    }
    fn text(
        &mut self,
        img: &mut RgbImage,
        pos: (u32, u32),
        text: &str,
        ink: Ink,
        metrics: Metrics,
        attrs: Attrs<'_>,
    ) {
        let mut buffer = Buffer::new(&mut self.fonts, metrics);
        let mut buffer = buffer.borrow_with(&mut self.fonts);
        buffer.set_text(text, &attrs, Shaping::Advanced, None);
        buffer.draw(
            &mut self.cache,
            Color::rgb(ink[0], ink[1], ink[2]),
            |x, y, w, h, c| {
                let [r, g, b, a] = c.as_rgba();
                for dy in 0..h {
                    for dx in 0..w {
                        let x = (pos.0 as i32 + x + dx as i32) as u32;
                        let y = (pos.1 as i32 + y + dy as i32) as u32;
                        if let Some(p) = img.get_pixel_mut_checked(x, y) {
                            p.0 = mix(p.0, [r, g, b], a);
                        }
                    }
                }
            },
        );
    }
    pub fn heading(
        &mut self,
        img: &mut RgbImage,
        pos: (u32, u32),
        text: &str,
        ink: Ink,
        size: f32,
    ) {
        self.text(
            img,
            pos,
            text,
            ink,
            Metrics::new(size, size + 10.),
            Attrs::new().family(Family::SansSerif).weight(Weight::BOLD),
        );
    }
    pub fn frame(
        &mut self,
        mut frame: Frame,
        crop: Option<&str>,
        sanitize: bool,
    ) -> Result<RgbImage> {
        if let Some(spec) = crop {
            frame.crop(spec)?;
        }
        ensure!(
            (1..=1024).contains(&frame.width)
                && (1..=512).contains(&frame.height)
                && frame.width * frame.height <= 100_000,
            "Invalid frame dimensions"
        );
        let mut img = RgbImage::from_pixel(
            frame.width * CELL + 2 * PAD,
            frame.height * LINE + 2 * PAD,
            Rgb(BG),
        );
        for (i, row) in frame
            .rows
            .iter_mut()
            .take(frame.height as usize)
            .enumerate()
        {
            if sanitize {
                redact(row)?;
            }
            let y = PAD + i as u32 * LINE;
            // Live captures include a blank continuation cell after wide glyphs.
            // Release fixtures already omit those blanks.
            let mut surplus = row
                .iter()
                .map(|r| r.0.width())
                .sum::<usize>()
                .saturating_sub(frame.width as usize);
            let mut continuation = false;
            let mut x = PAD;
            for Run(text, fg, bg, flags) in row.iter() {
                let (mut fg, mut bg) = (fg.unwrap_or(FG), bg.unwrap_or(BG));
                if flags & 16 != 0 {
                    std::mem::swap(&mut fg, &mut bg);
                }
                if flags & 4 != 0 {
                    fg = mix(bg, fg, 140);
                }
                let mut attrs = Attrs::new().family(Family::Monospace);
                if flags & 1 != 0 {
                    attrs = attrs.weight(Weight::BOLD);
                }
                if flags & 2 != 0 {
                    attrs = attrs.style(Style::Italic);
                }
                for g in text.graphemes(true) {
                    if continuation && surplus > 0 && g == " " {
                        surplus -= 1;
                        continuation = false;
                        continue;
                    }
                    continuation = g.width() > 1;
                    let w = g.width() as u32 * CELL;
                    if x + w > img.width() - PAD {
                        break;
                    }
                    if bg != BG {
                        rect(&mut img, x, y, w, LINE, bg);
                    }
                    if !g.trim().is_empty() {
                        self.text(
                            &mut img,
                            (x, y),
                            g,
                            fg,
                            Metrics::new(20., LINE as f32),
                            attrs.clone(),
                        );
                    }
                    if flags & 8 != 0 {
                        rect(&mut img, x, y + 24, w, 1, fg);
                    }
                    x += w;
                }
            }
        }
        Ok(img)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn crop_and_wide_cell_alignment() {
        let data = r#"{"width":3,"height":2,"rows":[[],[["界 ",null,null,0],[" ",[100,120,140],null,16]]]}"#;
        let frame = serde_json::from_str(data).unwrap();
        let image = Renderer::new()
            .unwrap()
            .frame(frame, Some("1:"), false)
            .unwrap();
        assert_eq!(image.dimensions(), (3 * CELL + 2 * PAD, LINE + 2 * PAD));
        assert_eq!(image.get_pixel(PAD + 2 * CELL, PAD).0, [100, 120, 140]);
    }

    #[test]
    fn masks_across_style_boundaries() -> Result<()> {
        let mut row = vec![
            Run("/home/alice a@".into(), None, None, 0),
            Run("example.org sk-123456789".into(), None, None, 1),
        ];
        redact(&mut row)?;
        assert_eq!(row[0].0, "••••••••••• ••");
        assert!(row[1].0.chars().all(|c| c == '•' || c == ' '));
        Ok(())
    }
}
