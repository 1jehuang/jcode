//! Render terminal screenshots and side-by-side release comparisons.
mod render;
use anyhow::{Context, Result, ensure};
use clap::{Parser, ValueEnum};
use image::{Rgb, RgbImage, imageops};
use render::{BG, Frame, Renderer, mix, rect};
use std::{fs, path::PathBuf};

#[derive(Clone, Copy, ValueEnum, PartialEq)]
enum Side {
    Before,
    After,
    Both,
}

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
                renderer.frame(Frame::plain(&fs::read_to_string(a)?), None, args.sanitize)?,
                renderer.frame(Frame::plain(&fs::read_to_string(b)?), None, args.sanitize)?,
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
fn changed(a: &RgbImage, b: &RgbImage, focus: &[u32]) -> Result<Option<Bounds>> {
    let (w, h) = (a.width().max(b.width()), a.height().max(b.height()));
    let [left, top, right, bottom] = if focus.is_empty() {
        [0, 0, w, h]
    } else {
        focus
            .try_into()
            .context("Expected four focus coordinates")?
    };
    ensure!(
        left < right && top < bottom && right <= w && bottom <= h,
        "Invalid focus region for {w}x{h} panels"
    );
    let mut bounds = [w, h, 0, 0];
    for y in top..bottom {
        for x in left..right {
            let pixel = |img: &RgbImage| img.get_pixel_checked(x, y).map_or(BG, |p| p.0);
            let (p, q) = (pixel(a), pixel(b));
            if (0..3).any(|i| p[i].abs_diff(q[i]) >= 18) {
                bounds = [
                    bounds[0].min(x),
                    bounds[1].min(y),
                    bounds[2].max(x + 1),
                    bounds[3].max(y + 1),
                ];
            }
        }
    }
    ensure!(
        focus.is_empty() || bounds[2] > 0,
        "No visible change in focus region"
    );
    Ok((bounds[2] > 0).then_some(bounds))
}

fn compose(renderer: &mut Renderer, a: RgbImage, b: RgbImage, args: &Args) -> Result<RgbImage> {
    let diff = if !args.no_highlight_diff || args.auto_crop {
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
    let panel = (x1 - x0).max(240);
    let header = if args.title.is_some() { 108 } else { 58 };
    let mut out = RgbImage::from_pixel(panel * 2 + 1, header + y1 - y0 + 10, Rgb(BG));
    let width = out.width();
    let height = out.height();
    let line = [44, 50, 62];
    if let Some(title) = &args.title {
        renderer.heading(&mut out, (20, 12), title, [238, 242, 250], 26.);
    }
    rect(&mut out, panel, header - 44, 1, height - header + 32, line);
    rect(&mut out, 0, header - 1, width, 1, line);
    for (side, img, label, origin, accent) in [
        (Side::Before, a, &args.before_label, 0, [246, 155, 139]),
        (Side::After, b, &args.after_label, panel + 1, [93, 220, 173]),
    ] {
        rect(&mut out, origin + 20, header - 30, 14, 3, accent);
        if side == Side::After {
            rect(&mut out, origin + 26, header - 36, 3, 15, accent);
        }
        renderer.heading(&mut out, (origin + 46, header - 45), label, accent, 21.);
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
        if let Some([l, t, r, d]) = diff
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
    fn unequal_heights_and_ansi_text() {
        let mut renderer = Renderer::new().unwrap();
        let a = renderer
            .frame(Frame::plain("\x1b[31mold\x1b[0m"), None, false)
            .unwrap();
        let b = renderer
            .frame(Frame::plain("new\nrow"), None, false)
            .unwrap();
        assert_eq!(a.width(), b.width());
        let args = Args::parse_from([
            "test",
            "--output",
            "sample.png",
            "--no-highlight-diff",
            "--title",
            "TUI header",
        ]);
        let out = compose(&mut renderer, a, b, &args).unwrap();
        assert_eq!(out.get_pixel(20, out.height() - 31).0, BG);
    }
}
