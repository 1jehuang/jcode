//! Render terminal screenshots and side-by-side release comparisons.
mod render;
use anyhow::{Context, Result, ensure};
use clap::{Parser, ValueEnum};
use image::{Rgb, RgbImage, imageops};
use render::{BG, Frame, Ink, Renderer, mix, rect};
use std::{fs, path::PathBuf};

#[derive(Clone, Copy, ValueEnum, PartialEq)]
enum Side {
    Before,
    After,
    Both,
}

const FULL_FRAME_CONFLICTS: [&str; 8] = [
    "cells",
    "crop_rows",
    "before_crop_rows",
    "after_crop_rows",
    "auto_crop",
    "focus",
    "highlight_side",
    "no_highlight_diff",
];

#[derive(Parser)]
#[command(about = "Render a client:cells screenshot or compare two PNG, text or cell captures")]
struct Args {
    #[arg(long)]
    output: PathBuf,
    #[arg(long, conflicts_with_all = ["before", "after", "before_cells", "after_cells", "before_text", "after_text"])]
    cells: Option<PathBuf>,
    #[arg(long)]
    crop_rows: Option<String>,
    #[arg(long)]
    before: Option<PathBuf>,
    #[arg(long)]
    after: Option<PathBuf>,
    #[arg(long)]
    before_cells: Option<PathBuf>,
    #[arg(long)]
    after_cells: Option<PathBuf>,
    #[arg(long)]
    before_text: Option<PathBuf>,
    #[arg(long)]
    after_text: Option<PathBuf>,
    #[arg(long)]
    before_crop_rows: Option<String>,
    #[arg(long)]
    after_crop_rows: Option<String>,
    #[arg(long, default_value = "Before")]
    before_label: String,
    #[arg(long, default_value = "After")]
    after_label: String,
    #[arg(long)]
    title: Option<String>,
    #[arg(long)]
    sanitize: bool,
    #[arg(long)]
    no_highlight_diff: bool,
    #[arg(long)]
    auto_crop: bool,
    /// Limit comparison to this pixel rectangle in the rendered panels (exclusive right/bottom).
    #[arg(long,num_args=4,value_names=["LEFT","TOP","RIGHT","BOTTOM"])]
    focus: Vec<u32>,
    /// Outline the full before frame's pixel region (exclusive right/bottom). Requires --after-focus.
    #[arg(long, num_args = 4, value_names = ["LEFT", "TOP", "RIGHT", "BOTTOM"],
          requires = "after_focus", conflicts_with_all = FULL_FRAME_CONFLICTS)]
    before_focus: Vec<u32>,
    /// Outline the full after frame's pixel region (exclusive right/bottom). Requires --before-focus.
    #[arg(long, num_args = 4, value_names = ["LEFT", "TOP", "RIGHT", "BOTTOM"],
          requires = "before_focus", conflicts_with_all = FULL_FRAME_CONFLICTS)]
    after_focus: Vec<u32>,
    #[arg(long, value_enum, default_value = "both")]
    highlight_side: Side,
}

fn main() -> Result<()> {
    let args = Args::parse();
    let mut renderer = Renderer::new()?;
    let cells = |path: &PathBuf| -> Result<Frame> { Ok(serde_json::from_slice(&fs::read(path)?)?) };
    let image = if let Some(path) = &args.cells {
        renderer.frame(cells(path)?, args.crop_rows.as_deref(), args.sanitize)?
    } else {
        let (before, after) = match (
            &args.before,
            &args.after,
            &args.before_cells,
            &args.after_cells,
            &args.before_text,
            &args.after_text,
        ) {
            (Some(a), Some(b), None, None, None, None) => {
                (image::open(a)?.into_rgb8(), image::open(b)?.into_rgb8())
            }
            (None, None, Some(a), Some(b), None, None) => (
                renderer.frame(cells(a)?, args.before_crop_rows.as_deref(), args.sanitize)?,
                renderer.frame(cells(b)?, args.after_crop_rows.as_deref(), args.sanitize)?,
            ),
            (None, None, None, None, Some(a), Some(b)) => (
                renderer.frame(Frame::plain(&fs::read_to_string(a)?)?, None, args.sanitize)?,
                renderer.frame(Frame::plain(&fs::read_to_string(b)?)?, None, args.sanitize)?,
            ),
            _ => anyhow::bail!(
                "Supply --cells or one matching --before/--after pair (PNG, -cells or -text)"
            ),
        };
        compose(&mut renderer, before, after, &args)?
    };
    if let Some(dir) = args.output.parent() {
        fs::create_dir_all(dir)?;
    }
    image.save_with_format(&args.output, image::ImageFormat::Png)?;
    println!(
        "Wrote {} ({}x{})",
        args.output.display(),
        image.width(),
        image.height()
    );
    Ok(())
}

type Bounds = [u32; 4];

fn checked_bounds(focus: &[u32], w: u32, h: u32) -> Result<Bounds> {
    let [left, top, right, bottom] = focus
        .try_into()
        .context("Expected four focus coordinates")?;
    ensure!(
        left < right && top < bottom && right <= w && bottom <= h,
        "Invalid focus region for {w}x{h} panels"
    );
    Ok([left, top, right, bottom])
}

fn visible(p: Ink, q: Ink) -> bool {
    (0..3).any(|i| p[i].abs_diff(q[i]) >= 18)
}

fn matching_bounds(
    [left, top, right, bottom]: Bounds,
    mut matches: impl FnMut(u32, u32) -> bool,
) -> Option<Bounds> {
    let mut bounds = [right, bottom, 0, 0];
    for y in top..bottom {
        for x in left..right {
            if matches(x, y) {
                bounds = [
                    bounds[0].min(x),
                    bounds[1].min(y),
                    bounds[2].max(x + 1),
                    bounds[3].max(y + 1),
                ];
            }
        }
    }
    (bounds[2] > 0).then_some(bounds)
}

fn changed(a: &RgbImage, b: &RgbImage, focus: &[u32]) -> Result<Option<Bounds>> {
    let (w, h) = (a.width().max(b.width()), a.height().max(b.height()));
    let area = if focus.is_empty() {
        [0, 0, w, h]
    } else {
        checked_bounds(focus, w, h)?
    };
    let bounds = matching_bounds(area, |x, y| {
        let pixel = |img: &RgbImage| img.get_pixel_checked(x, y).map_or(BG, |p| p.0);
        visible(pixel(a), pixel(b))
    });
    ensure!(
        focus.is_empty() || bounds.is_some(),
        "No visible change in focus region"
    );
    Ok(bounds)
}

fn paired_focus(a: &RgbImage, b: &RgbImage, args: &Args, stroke: u32) -> Result<[Bounds; 2]> {
    let (w, h) = a.dimensions();
    ensure!(
        b.dimensions() == (w, h),
        "Full frames must have matching dimensions"
    );
    let before = checked_bounds(&args.before_focus, w, h)?;
    let after = checked_bounds(&args.after_focus, w, h)?;

    // Sample the margin under the outline, never unrelated parts of the screen.
    // Use three corners so a single stray pixel can't change the background.
    let [l, t, r, d] = before;
    let bg = if a.get_pixel(l, t) == a.get_pixel(r - 1, t) {
        a.get_pixel(l, t).0
    } else {
        a.get_pixel(l, d - 1).0
    };

    // Require a change inside the outlines, not just elsewhere in the terminal.
    // Also align the ink without blank margins: a row merely moving isn't a change.
    let mut changed_in_place = false;
    let mut content = |img: &RgbImage, [l, t, r, d]: Bounds| -> Result<Bounds> {
        ensure!(
            r - l > 2 * stroke && d - t > 2 * stroke,
            "Focus too small for an outline"
        );
        let inner = [l + stroke, t + stroke, r - stroke, d - stroke];
        let [x, y, right, bottom] = matching_bounds(inner, |x, y| {
            changed_in_place |= visible(a.get_pixel(x, y).0, b.get_pixel(x, y).0);
            visible(img.get_pixel(x, y).0, bg)
        })
        .unwrap_or([0; 4]);
        Ok([x, y, right - x, bottom - y])
    };
    let [ax, ay, aw, ah] = content(a, before)?;
    let [bx, by, bw, bh] = content(b, after)?;
    let different = (aw, ah) != (bw, bh)
        || (0..ah).any(|y| {
            (0..aw).any(|x| visible(a.get_pixel(ax + x, ay + y).0, b.get_pixel(bx + x, by + y).0))
        });
    ensure!(
        changed_in_place && different,
        "No visible change in paired focus regions"
    );
    Ok([before, after])
}

fn compose(renderer: &mut Renderer, a: RgbImage, b: RgbImage, args: &Args) -> Result<RgbImage> {
    let stroke = (a.width() / 300).clamp(1, 5);
    let outlines = (!args.before_focus.is_empty())
        .then(|| paired_focus(&a, &b, args, stroke))
        .transpose()?;
    let diff = if outlines.is_none() && (!args.no_highlight_diff || args.auto_crop) {
        changed(&a, &b, &args.focus)?
    } else {
        None
    };
    let (w, h) = (a.width().max(b.width()), a.height().max(b.height()));
    let [x0, y0, x1, y1] = match diff {
        Some([l, t, r, d]) if args.auto_crop => [
            l.saturating_sub(48),
            t.saturating_sub(36),
            (r + 48).min(w),
            (d + 36).min(h),
        ],
        _ => [0, 0, w, h],
    };
    let (panel, scale) = if outlines.is_some() {
        (w, (w as f32 / 760.).clamp(1., 2.25))
    } else {
        ((x1 - x0).max(240), 1.)
    };
    let px = |n: u32| (n as f32 * scale).round() as u32;
    let header = px(if args.title.is_some() { 108 } else { 58 });
    let mut out = RgbImage::from_pixel(panel * 2 + 1, header + y1 - y0 + px(10), Rgb(BG));
    let width = out.width();
    let height = out.height();
    let line = [44, 50, 62];
    if let Some(title) = &args.title {
        renderer.heading(
            &mut out,
            (px(20), px(12)),
            title,
            [238, 242, 250],
            26. * scale,
        );
    }
    rect(
        &mut out,
        panel,
        header - px(44),
        1,
        height - header + px(32),
        line,
    );
    rect(&mut out, 0, header - 1, width, 1, line);
    for (side, img, label, origin, accent) in [
        (Side::Before, a, &args.before_label, 0, [246, 155, 139]),
        (Side::After, b, &args.after_label, panel + 1, [93, 220, 173]),
    ] {
        let (x, y) = (origin + px(20), header - px(30));
        rect(&mut out, x, y, px(14), px(3), accent);
        if side == Side::After {
            let (x, y) = (origin + px(26), header - px(36));
            rect(&mut out, x, y, px(3), px(15), accent);
        }
        renderer.heading(
            &mut out,
            (origin + px(46), header - px(45)),
            label,
            accent,
            21. * scale,
        );
        if x0 >= img.width() || y0 >= img.height() {
            continue;
        }
        let view = imageops::crop_imm(
            &img,
            x0,
            y0,
            x1.min(img.width()) - x0,
            y1.min(img.height()) - y0,
        );
        imageops::replace(&mut out, &*view, i64::from(origin), i64::from(header));
        if let Some([before, after]) = outlines {
            let [l, t, r, d] = if side == Side::Before { before } else { after };
            for y in [t, d - stroke] {
                rect(&mut out, origin + l, header + y, r - l, stroke, accent);
            }
            for x in [l, r - stroke] {
                rect(&mut out, origin + x, header + t, stroke, d - t, accent);
            }
        } else if let Some([l, t, r, d]) = diff
            && !args.no_highlight_diff
            && (args.highlight_side == Side::Both || args.highlight_side == side)
        {
            let left = origin + l.saturating_sub(x0 + 8);
            let top = header + t.saturating_sub(y0 + 5);
            let bottom = header + (d + 5).min(y1) - y0;
            for y in top..bottom {
                for x in left..origin + (r + 8).min(x1) - x0 {
                    let p = out.get_pixel_mut(x, y);
                    p.0 = mix(p.0, accent, 28);
                }
            }
            rect(&mut out, origin, top, 4, bottom - top, accent);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_frame_requires_both_outlines_and_no_other_highlighting_or_cropping() {
        let base = "test --output out.png";
        let before = "--before-focus 0 0 80 50";
        let after = "--after-focus 5 30 100 80";
        let parse = |s: &str| Args::try_parse_from(s.split_whitespace());
        assert!(parse(&format!("{base} {before}")).is_err());
        assert!(parse(&format!("{base} {after}")).is_err());
        assert!(parse(&format!("{base} {before} {after}")).is_ok());
        for other in [
            "--cells single.json",
            "--crop-rows 1:2",
            "--before-crop-rows 1:2",
            "--after-crop-rows 1:2",
            "--auto-crop",
            "--focus 0 0 80 50",
            "--highlight-side both",
            "--no-highlight-diff",
        ] {
            assert!(
                parse(&format!("{base} {before} {after} {other}")).is_err(),
                "{other}"
            );
        }
    }

    #[test]
    fn full_frame_rejects_unrelated_changes_and_moved_identical_content() {
        let mut args = Args::parse_from(
            "test --output out.png --before-focus 0 0 80 50 --after-focus 5 50 100 100"
                .split_whitespace(),
        );
        let mut a = RgbImage::from_pixel(100, 100, Rgb(BG));
        rect(&mut a, 10, 10, 40, 20, [240; 3]);
        let mut b = a.clone();
        rect(&mut b, 90, 0, 10, 10, [160; 3]);
        assert!(paired_focus(&a, &b, &args, 1).is_err());
        rect(&mut b, 10, 10, 40, 20, BG);
        rect(&mut b, 20, 60, 40, 20, [240; 3]);
        a.put_pixel(0, 0, Rgb([240; 3])); // A stray pixel hidden by the outline.
        assert!(paired_focus(&a, &b, &args, 1).is_err());
        b.put_pixel(20, 60, Rgb([200; 3]));
        assert!(paired_focus(&a, &b, &args, 1).is_ok());
        assert!(paired_focus(&a, &RgbImage::new(101, 100), &args, 1).is_err());
        for invalid in [[5, 50, 101, 100], [5, 50, 5, 100], [5, 50, 7, 100]] {
            args.after_focus = invalid.to_vec();
            assert!(paired_focus(&a, &b, &args, 1).is_err());
        }
    }

    #[test]
    fn full_cell_frames_only_change_pixels_on_the_inside_edges() -> Result<()> {
        let args = Args::try_parse_from(
            "test --output out.png --before-cells a --after-cells b \
             --before-focus 0 0 80 48 --after-focus 8 40 100 88"
                .split_whitespace(),
        )?;
        let mut renderer = Renderer::new()?;
        let old = r#"{"width":20,"height":2,"rows":[[["old",null,null,0]],[]]}"#;
        let new = r#"{"width":20,"height":2,"rows":[[],[["new",null,null,0]]]}"#;
        let a = renderer.frame(serde_json::from_str(old)?, None, false)?;
        let b = renderer.frame(serde_json::from_str(new)?, None, false)?;
        let out = compose(&mut renderer, a.clone(), b.clone(), &args)?;
        assert_eq!(out.dimensions(), (2 * a.width() + 1, 58 + a.height() + 10));
        for (img, origin, [l, t, r, d], accent) in [
            (&a, 0, [0, 0, 80, 48], [246, 155, 139]),
            (&b, a.width() + 1, [8, 40, 100, 88], [93, 220, 173]),
        ] {
            for (x, y, p) in img.enumerate_pixels() {
                let edge = (l..r).contains(&x)
                    && (t..d).contains(&y)
                    && (x == l || x + 1 == r || y == t || y + 1 == d);
                assert_eq!(
                    out.get_pixel(origin + x, 58 + y).0,
                    if edge { accent } else { p.0 }
                );
            }
        }
        Ok(())
    }

    #[test]
    fn focus_ignores_status_widgets_and_rejects_empty_regions() {
        let a = RgbImage::from_pixel(400, 200, Rgb(BG));
        let mut b = a.clone();
        rect(&mut b, 120, 70, 60, 20, [240; 3]);
        rect(&mut b, 4, 180, 380, 14, [160; 3]);
        assert_eq!(
            changed(&a, &b, &[100, 60, 190, 100]).unwrap(),
            Some([120, 70, 180, 90])
        );
        assert!(changed(&a, &b, &[0, 0, 40, 40]).is_err());
        assert!(changed(&a, &b, &[0, 0, 410, 100]).is_err());
        assert_eq!(changed(&a, &a, &[]).unwrap(), None);
    }

    #[test]
    fn after_only_crop_keeps_before_untinted() {
        let a = RgbImage::from_pixel(400, 200, Rgb(BG));
        let mut b = a.clone();
        rect(&mut b, 120, 70, 60, 20, [240; 3]);
        let args = Args::parse_from([
            "test",
            "--output",
            "sample.png",
            "--highlight-side",
            "after",
            "--auto-crop",
        ]);
        let out = compose(&mut Renderer::new().unwrap(), a, b, &args).unwrap();
        assert!(out.width() < 800 && out.height() < 200);
        let y = 58 + 36;
        assert_eq!(out.get_pixel(0, y).0, BG);
        assert_eq!(out.get_pixel(48, y).0, BG);
        assert_eq!(out.get_pixel(out.width() / 2 + 1, y).0, [93, 220, 173]);
    }

    #[test]
    fn unequal_heights_and_ansi_text() -> Result<()> {
        let mut renderer = Renderer::new()?;
        let a = renderer.frame(Frame::plain("\x1b[31mold\x1b[0m")?, None, false)?;
        let b = renderer.frame(Frame::plain("new\nrow")?, None, false)?;
        assert_eq!(a.width(), b.width());
        let args = Args::parse_from([
            "test",
            "--output",
            "sample.png",
            "--no-highlight-diff",
            "--title",
            "TUI header",
        ]);
        let out = compose(&mut renderer, a, b, &args)?;
        assert_eq!(out.get_pixel(20, out.height() - 31).0, BG);
        Ok(())
    }
}
