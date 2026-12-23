//! Resize probe for the cached Form SVG. Three terminal widths must produce
//! three distinct PNGs from a single Form call. Re-rasterize at the original
//! width as a timing comparison, not a machine-dependent speedup assertion.
//!
//! `cargo test --release -p jcode-tui-mermaid --test layout_cache_resize_probe -- --ignored --nocapture`

#![cfg(feature = "renderer")]

use std::path::PathBuf;
use std::time::Instant;

use jcode_tui_mermaid::{RenderResult, debug_stats, render_mermaid_untracked};

// Mobile's 14-node example includes branches, merges and a feedback loop.
const CHAT: &str = include_str!("../../../vendor/form-mermaid/tests/fixtures/chat.mmd");

struct Rendered {
    hash: u64,
    path: PathBuf,
    png_width: u32,
    wall_ms: f64,
}

fn render_at(cells: u16, expect_svg_hit: bool) -> Rendered {
    let before = debug_stats();
    let start = Instant::now();
    let rendered = match render_mermaid_untracked(CHAT, Some(cells)) {
        RenderResult::Image {
            hash, path, width, ..
        } => Rendered {
            hash,
            path,
            png_width: width,
            wall_ms: start.elapsed().as_secs_f64() * 1000.0,
        },
        RenderResult::Error(error) => panic!("render at {cells} cells failed: {error}"),
    };
    let after = debug_stats();
    assert_eq!(
        after.render_success,
        before.render_success + 1,
        "{cells} cells: expected a new rasterization, not a PNG cache hit"
    );
    assert!(
        after.last_png_ms.is_some_and(|ms| ms > 0.0),
        "{cells} cells: PNG stage did not run"
    );
    assert_eq!(
        after.layout_cache_entries, 1,
        "one source must retain one Form SVG"
    );
    assert_eq!(
        after.layout_cache_hits - before.layout_cache_hits,
        u64::from(expect_svg_hit),
        "{cells} cells: unexpected SVG cache hit count"
    );
    assert_eq!(
        after.layout_cache_misses - before.layout_cache_misses,
        u64::from(!expect_svg_hit),
        "{cells} cells: unexpected Form computation count"
    );
    let layout_ms = after.last_layout_ms.expect("Form stage timing");
    if expect_svg_hit {
        assert_eq!(layout_ms, 0.0, "{cells} cells: cached SVG must skip Form");
    } else {
        assert!(layout_ms > 0.0, "{cells} cells: cold render must run Form");
    }
    eprintln!(
        "{cells} cells ({} px): Form {layout_ms:.3} ms, SVG preparation {:.3} ms, PNG {:.3} ms, wall {:.3} ms",
        rendered.png_width,
        after.last_svg_ms.expect("SVG preparation timing"),
        after.last_png_ms.expect("PNG timing"),
        rendered.wall_ms
    );
    rendered
}

#[test]
#[ignore = "resize probe: run explicitly with --ignored --nocapture"]
fn layout_cache_resize_probe() {
    let cache = tempfile::tempdir().expect("create isolated cache");
    let _guards = ["XDG_CACHE_HOME", "LOCALAPPDATA", "HOME"]
        .map(|key| jcode_env::EnvVarGuard::set(key, cache.path()));
    let base = debug_stats();
    assert_eq!(base.render_size_backend, "form-mermaid");

    // Widths cross the 85% PNG reuse threshold at each step.
    let first = render_at(120, false);
    let second = render_at(200, true);
    let third = render_at(260, true);
    let resized = debug_stats();
    assert_eq!(resized.layout_cache_misses - base.layout_cache_misses, 1);
    assert_eq!(resized.layout_cache_hits - base.layout_cache_hits, 2);
    assert_eq!(resized.render_success - base.render_success, 3);
    assert!(
        first.png_width < second.png_width && second.png_width < third.png_width,
        "expected distinct ascending PNG widths, got {} / {} / {}",
        first.png_width,
        second.png_width,
        third.png_width
    );

    // All three variants must still exist. Remove just these PNGs so the
    // original width cannot reuse a wider rendition via disk discovery.
    for rendered in [&first, &second, &third] {
        assert_eq!(rendered.hash, first.hash);
        assert!(
            rendered.path.starts_with(cache.path()),
            "expected a private cache"
        );
        std::fs::remove_file(&rendered.path).expect("evict distinct width-bucket PNG");
    }
    let warm = render_at(120, true);
    assert_eq!(warm.path, first.path);
    assert_eq!(warm.png_width, first.png_width);
    eprintln!(
        "120 cells: cold {:.3} ms, cached SVG {:.3} ms",
        first.wall_ms, warm.wall_ms
    );
}
