//! Compare a cold wide PNG with one rasterized from the Form SVG cached by
//! a narrow render. The two independent Form runs also check determinism.
//!
//! Each cell clears only this test's private cache between the wide baseline
//! and the narrow render. After evicting just the narrow PNG, the wide render
//! must hit the SVG tier, even when it also switches aspect profiles. Compare
//! bytes first, then decoded pixels to distinguish PNG encoder differences.
//!
//! `cargo test -p jcode-tui-mermaid --test layout_cache_cross_width_parity -- --ignored --nocapture`

#![cfg(feature = "renderer")]

use std::path::{Path, PathBuf};

use jcode_tui_mermaid::{
    RenderResult, clear_cache, debug_stats, render_mermaid_untracked, with_preferred_aspect_ratio,
};

/// Narrow terminal width (cells): the render whose computed layout gets
/// reused across the width change.
const NARROW_CELLS: u16 = 90;
/// Wide terminal width (cells): the cold baseline and the cached-layout
/// re-render compared for parity.
const WIDE_CELLS: u16 = 200;

const BRANCH: &str = "flowchart LR
    A[Ingest] --> B{Valid?}
    B -->|yes| C[Store]
    B -->|no| D[Reject]
    C --> E[Index]
    E --> F[Serve]";
const RETRY: &str = include_str!("../../../vendor/form-mermaid/tests/fixtures/retry.mmd");
const BUILD: &str = include_str!("../../../vendor/form-mermaid/tests/fixtures/build.mmd");

struct Rendered {
    hash: u64,
    path: PathBuf,
    width: u32,
    bytes: Vec<u8>,
}

/// Render and read back the PNG, panicking on render or read errors.
fn render_png(label: &str, content: &str, width_cells: u16) -> Rendered {
    match render_mermaid_untracked(content, Some(width_cells)) {
        RenderResult::Image {
            hash, path, width, ..
        } => {
            let bytes = std::fs::read(&path)
                .unwrap_or_else(|e| panic!("{label}: read {} failed: {e}", path.display()));
            Rendered {
                hash,
                path,
                width,
                bytes,
            }
        }
        RenderResult::Error(error) => {
            panic!("{label}: render at {width_cells} cells failed: {error}")
        }
    }
}

fn decode_rgba(label: &str, bytes: &[u8]) -> image::RgbaImage {
    image::load_from_memory(bytes)
        .unwrap_or_else(|e| panic!("{label}: PNG decode failed: {e}"))
        .to_rgba8()
}

/// `None` when the images are pixel-identical; otherwise a precise
/// description of the divergence (dimensions, differing-pixel count, first
/// differing pixel, and the bounding box of all differing pixels).
fn pixel_diff_details(a: &image::RgbaImage, b: &image::RgbaImage) -> Option<String> {
    if a.dimensions() != b.dimensions() {
        let (aw, ah) = a.dimensions();
        let (bw, bh) = b.dimensions();
        return Some(format!("dimensions differ: {aw}x{ah} vs {bw}x{bh}"));
    }
    if a.as_raw() == b.as_raw() {
        return None;
    }
    let (width, height) = a.dimensions();
    let mut first = None;
    let mut count: u64 = 0;
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (width, height, 0u32, 0u32);
    for y in 0..height {
        for x in 0..width {
            if a.get_pixel(x, y) != b.get_pixel(x, y) {
                if first.is_none() {
                    first = Some((x, y));
                }
                count += 1;
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
    }
    let (fx, fy) = first.expect("raw buffers differ, so some pixel must differ");
    Some(format!(
        "{count} of {width}x{height} pixels differ; first differing pixel at ({fx},{fy}); \
         differing region x {min_x}..={max_x}, y {min_y}..={max_y}"
    ))
}

struct CellOutcome {
    report: String,
    encoder_finding: Option<String>,
    parity_failure: Option<String>,
}

/// Run the five-step cross-width protocol for one fixture cell. Counter and
/// mechanism assertions panic (probe setup failures); the parity comparison
/// itself is returned so every cell in the matrix gets evaluated and reported
/// before the final verdict.
fn run_cell(
    label: &str,
    content: &str,
    expected_path_marker: Option<&str>,
    cache_root: &Path,
) -> CellOutcome {
    // (1) Cold render at the wide width: the parity baseline.
    let stats0 = debug_stats();
    let baseline = render_png(label, content, WIDE_CELLS);
    let stats1 = debug_stats();
    assert_eq!(
        stats1.layout_cache_misses,
        stats0.layout_cache_misses + 1,
        "{label}: cold wide render must compute the layout (layout-tier miss)"
    );
    assert_eq!(
        stats1.layout_cache_hits, stats0.layout_cache_hits,
        "{label}: cold wide render must not hit the layout tier"
    );
    if let Some(marker) = expected_path_marker {
        let name = baseline.path.file_name().and_then(|n| n.to_str());
        assert!(
            name.is_some_and(|n| n.contains(marker)),
            "{label}: non-default profile must be live (cache file {name:?} lacks {marker:?})"
        );
    }

    // (2) clear_cache deletes every PNG, so check the actual renderer path
    // before clearing, not just the platform-specific environment override.
    assert!(
        baseline.path.starts_with(cache_root),
        "{label}: refusing to clear a shared cache: {}",
        baseline.path.display()
    );
    clear_cache().unwrap_or_else(|e| panic!("{label}: clear_cache failed: {e}"));
    assert!(
        !baseline.path.exists(),
        "{label}: clear_cache must remove the wide PNG from disk"
    );

    // (3) Always compute the reusable SVG under the default profile.
    let narrow = with_preferred_aspect_ratio(None, || render_png(label, content, NARROW_CELLS));
    assert_eq!(
        narrow.hash, baseline.hash,
        "{label}: content hash must be stable across renders"
    );
    let stats2 = debug_stats();
    assert_eq!(
        stats2.layout_cache_misses,
        stats1.layout_cache_misses + 1,
        "{label}: post-clear narrow render must recompute the layout \
         (clear_cache must clear the layout tier)"
    );
    assert_eq!(
        stats2.layout_cache_hits, stats1.layout_cache_hits,
        "{label}: post-clear narrow render must not hit the layout tier"
    );
    assert_ne!(
        narrow.path,
        baseline.path,
        "{label}: narrow and wide renders must land in different PNG width buckets \
         (both mapped to {})",
        narrow.path.display()
    );
    assert!(
        narrow.width < baseline.width,
        "{label}: expected a narrower PNG"
    );
    if let Some(marker) = expected_path_marker {
        assert!(
            !narrow
                .path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .contains(marker),
            "{label}: narrow render must use the default profile"
        );
    }

    // (4) Evict ONLY the PNG tier; the layout tier stays warm.
    assert!(narrow.path.starts_with(cache_root));
    std::fs::remove_file(&narrow.path).expect("evict narrow PNG");

    // (5) Wide render again: must reuse the narrow render's layout and
    // rasterize output identical to the cold wide baseline.
    let cached = render_png(label, content, WIDE_CELLS);
    let stats3 = debug_stats();
    assert_eq!(
        stats3.layout_cache_hits,
        stats2.layout_cache_hits + 1,
        "{label}: wide re-render must reuse the layout computed during the narrow render \
         (layout-tier hit)"
    );
    assert_eq!(
        stats3.layout_cache_misses, stats2.layout_cache_misses,
        "{label}: wide re-render must not recompute the layout"
    );
    assert_eq!(
        stats3.last_layout_ms,
        Some(0.0),
        "{label}: Form must not run on a cache hit"
    );
    assert_eq!(
        stats3.layout_cache_entries, 1,
        "{label}: widths and profiles must share one SVG"
    );
    assert_eq!(
        cached.path, baseline.path,
        "{label}: both wide renders must target the same cache path \
         (same width bucket and profile)"
    );

    let byte_equal = baseline.bytes == cached.bytes;
    let mut encoder_finding = None;
    let mut parity_failure = None;
    let mut pixel_equal = byte_equal;
    if !byte_equal {
        let img_a = decode_rgba(label, &baseline.bytes);
        let img_b = decode_rgba(label, &cached.bytes);
        match pixel_diff_details(&img_a, &img_b) {
            None => {
                pixel_equal = true;
                encoder_finding = Some(format!(
                    "{label}: pixels identical but bytes differ ({} vs {} bytes): \
                     PNG encoder nondeterminism",
                    baseline.bytes.len(),
                    cached.bytes.len()
                ));
            }
            Some(details) => {
                parity_failure = Some(format!(
                    "{label}: cross-width parity failure (cold wide render vs \
                     narrow-computed cached layout at {WIDE_CELLS} cells): {details}"
                ));
            }
        }
    }

    CellOutcome {
        report: format!(
            "{label:<24} hash={:016x} cold-wide={} bytes, cached-layout-wide={} bytes, \
             byte_equal={byte_equal}, pixel_equal={pixel_equal}",
            baseline.hash,
            baseline.bytes.len(),
            cached.bytes.len()
        ),
        encoder_finding,
        parity_failure,
    }
}

#[test]
#[ignore = "cross-width parity probe: run explicitly with --ignored --nocapture"]
fn layout_cache_cross_width_parity() {
    let cache = tempfile::tempdir().expect("create isolated cache");
    let _guards = ["XDG_CACHE_HOME", "LOCALAPPDATA", "HOME"]
        .map(|key| jcode_env::EnvVarGuard::set(key, cache.path()));
    assert_eq!(debug_stats().render_size_backend, "form-mermaid");

    // (fixture, source, wide aspect profile, expected wide cache-path marker).
    let cells = [
        ("branch", BRANCH, None, None),
        ("retry-loop", RETRY, None, None),
        ("build-aspect2.0", BUILD, Some(2.0), Some("_a2000")),
    ];

    let mut reports = Vec::new();
    let mut encoder_findings = Vec::new();
    let mut parity_failures = Vec::new();

    for (kind, content, aspect, path_marker) in cells {
        let label = format!("{kind}@{NARROW_CELLS}->{WIDE_CELLS}");
        let outcome = with_preferred_aspect_ratio(aspect, || {
            run_cell(&label, content, path_marker, cache.path())
        });
        reports.push(outcome.report);
        encoder_findings.extend(outcome.encoder_finding);
        parity_failures.extend(outcome.parity_failure);
    }

    eprintln!("--- layout cache cross-width parity probe ---");
    eprintln!(
        "render_size_backend: {} (build profile: {})",
        debug_stats().render_size_backend,
        if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        }
    );
    for line in &reports {
        eprintln!("{line}");
    }
    if encoder_findings.is_empty() {
        eprintln!("encoder determinism: all cells byte-identical");
    } else {
        eprintln!("FINDING: PNG encoder nondeterminism (pixel-equal, byte-different):");
        for line in &encoder_findings {
            eprintln!("  {line}");
        }
    }

    assert_eq!(reports.len(), 3, "probe must cover every matrix cell");
    assert!(
        parity_failures.is_empty(),
        "CROSS-WIDTH PARITY FAILURES (a cached Form SVG rasterized at a new width \
         diverged from a cold render at that width):\n{}",
        parity_failures.join("\n")
    );
}
