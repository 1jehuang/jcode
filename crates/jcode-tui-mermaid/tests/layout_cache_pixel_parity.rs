//! Same-width pixel parity for the Form SVG cache.
//!
//! For each flowchart and width, delete the first PNG from a private cache.
//! This invalidates its memory entry on lookup without evicting the SVG. The
//! second render must hit the SVG tier and match the original pixels. Report
//! differences limited to PNG encoding separately.
//!
//! `#[ignore]`-d: run explicitly with
//! `cargo test -p jcode-tui-mermaid --test layout_cache_pixel_parity -- --ignored --nocapture`

#![cfg(feature = "renderer")]

use jcode_tui_mermaid::{RenderResult, debug_stats, render_mermaid_untracked};

/// Render and return (hash, png path, png bytes), panicking on render errors.
fn render_png(label: &str, content: &str, width: u16) -> (u64, std::path::PathBuf, Vec<u8>) {
    match render_mermaid_untracked(content, Some(width)) {
        RenderResult::Image { hash, path, .. } => {
            let bytes = std::fs::read(&path)
                .unwrap_or_else(|e| panic!("{label}: read {} failed: {e}", path.display()));
            (hash, path, bytes)
        }
        RenderResult::Error(error) => panic!("{label}: render failed: {error}"),
    }
}

/// Decode a PNG to RGBA8 pixels for the byte-mismatch fallback comparison.
fn decode_rgba(label: &str, bytes: &[u8]) -> image::RgbaImage {
    image::load_from_memory(bytes)
        .unwrap_or_else(|e| panic!("{label}: PNG decode failed: {e}"))
        .to_rgba8()
}

#[test]
#[ignore = "pixel-parity probe: run explicitly with --ignored --nocapture"]
fn layout_cache_hit_renders_pixel_identical_png_across_flowcharts_and_widths() {
    let cache = tempfile::tempdir().expect("create isolated cache");
    let _guards = ["XDG_CACHE_HOME", "LOCALAPPDATA", "HOME"]
        .map(|key| jcode_env::EnvVarGuard::set(key, cache.path()));
    assert_eq!(debug_stats().render_size_backend, "form-mermaid");

    let fixtures = [
        (
            "branch-merge",
            include_str!("../../../vendor/form-mermaid/tests/fixtures/build.mmd"),
        ),
        (
            "parallel-loop",
            include_str!("../../../vendor/form-mermaid/tests/fixtures/labels.mmd"),
        ),
        (
            "dashed-thick",
            "flowchart RL\nInbox[Inbox] -.-> Draft[Draft] ==> Sent((Sent))",
        ),
    ];
    // 90 matches the width used across the crate's unit tests; 147 is a
    // deliberately non-default width (different PNG width bucket / target
    // size math).
    let widths: [u16; 2] = [90, 147];

    let mut report: Vec<String> = Vec::new();
    let mut encoder_nondeterminism: Vec<String> = Vec::new();

    for width in widths {
        for (kind, source) in &fixtures {
            // A comment changes the source key, not the diagram. Both widths
            // get a cold baseline despite the width-independent SVG cache.
            let content = format!("{source}\n%% width {width}");
            let label = format!("{kind}@w{width}");

            // (1) Fresh render: unique content per cell, so the layout tier
            // must MISS and compute the layout.
            let stats0 = debug_stats();
            let (hash, path_a, bytes_a) = render_png(&label, &content, width);
            let stats1 = debug_stats();
            assert_eq!(
                stats1.layout_cache_misses,
                stats0.layout_cache_misses + 1,
                "{label}: fresh render must be a layout-tier miss"
            );
            assert_eq!(
                stats1.layout_cache_hits, stats0.layout_cache_hits,
                "{label}: fresh render must not hit the layout tier"
            );

            // (2) Evict only the PNG tier.
            assert!(
                path_a.starts_with(cache.path()),
                "{label}: expected a private cache"
            );
            std::fs::remove_file(&path_a)
                .unwrap_or_else(|e| panic!("{label}: evict {} failed: {e}", path_a.display()));

            let (hash_b, path_b, bytes_b) = render_png(&label, &content, width);
            let stats2 = debug_stats();
            assert_eq!(hash, hash_b, "{label}: content hash must be stable");
            assert_eq!(
                path_a, path_b,
                "{label}: same width must use the same PNG path"
            );
            assert_eq!(
                stats2.last_layout_ms,
                Some(0.0),
                "{label}: cached SVG must skip Form"
            );
            assert_eq!(
                stats2.layout_cache_hits,
                stats1.layout_cache_hits + 1,
                "{label}: second render must be a layout-cache hit (PNG tier evicted)"
            );
            assert_eq!(
                stats2.layout_cache_misses, stats1.layout_cache_misses,
                "{label}: second render must not re-compute the layout"
            );
            assert!(
                path_b.exists(),
                "{label}: second render must re-materialize the PNG on disk"
            );

            // (3) Byte-for-byte parity (byte equality implies pixel equality).
            let byte_equal = bytes_a == bytes_b;
            let mut pixel_equal = byte_equal;
            if !byte_equal {
                // Fallback: decode and pixel-compare before declaring failure.
                // Pixel-equal but byte-different output means the PNG encoder
                // is nondeterministic, which is a finding, not a parity bug.
                let img_a = decode_rgba(&label, &bytes_a);
                let img_b = decode_rgba(&label, &bytes_b);
                pixel_equal =
                    img_a.dimensions() == img_b.dimensions() && img_a.as_raw() == img_b.as_raw();
                assert!(
                    pixel_equal,
                    "{label}: PIXEL PARITY FAILURE: cached-layout render differs from \
                     fresh-layout render ({}x{} vs {}x{}, {} vs {} bytes)",
                    img_a.width(),
                    img_a.height(),
                    img_b.width(),
                    img_b.height(),
                    bytes_a.len(),
                    bytes_b.len()
                );
                encoder_nondeterminism.push(format!(
                    "{label}: pixels identical but bytes differ ({} vs {} bytes)",
                    bytes_a.len(),
                    bytes_b.len()
                ));
            }

            report.push(format!(
                "{label:<16} hash={hash:016x} fresh={} bytes, cached-layout={} bytes, \
                 byte_equal={byte_equal}, pixel_equal={pixel_equal}",
                bytes_a.len(),
                bytes_b.len()
            ));
        }
    }

    eprintln!("--- layout cache pixel-parity probe ---");
    for line in &report {
        eprintln!("{line}");
    }
    if encoder_nondeterminism.is_empty() {
        eprintln!("encoder determinism: all cells byte-identical");
    } else {
        eprintln!("FINDING: PNG encoder nondeterminism (pixel-equal, byte-different):");
        for line in &encoder_nondeterminism {
            eprintln!("  {line}");
        }
    }
    assert_eq!(
        report.len(),
        fixtures.len() * widths.len(),
        "probe must cover every fixture x width cell"
    );
}
