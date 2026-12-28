//! Fill and overflow the 32-entry Form SVG cache with 50 distinct flowcharts.
//! Each cached source contributes at most 65,536 SVG bytes. Process RSS also
//! includes the rasterizer, fonts, PNG cache metadata and allocator overhead.
//!
//! `cargo test -p jcode-tui-mermaid --test layout_cache_memory_probe -- --ignored --nocapture`

#![cfg(feature = "renderer")]

use std::fmt::Write;

use jcode_tui_mermaid::{
    RenderResult, debug_memory_profile, debug_stats, render_mermaid_untracked,
};

/// VmRSS from /proc/self/status, in bytes (Linux only).
fn vm_rss_bytes() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let value = status
        .lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))?;
    Some(
        value
            .trim()
            .strip_suffix("kB")?
            .trim()
            .parse::<u64>()
            .ok()?
            * 1024,
    )
}

/// Vary the source and chain length while keeping every flowchart small.
fn probe_diagram(idx: usize) -> String {
    let mut out = format!("flowchart LR\n    P0[Probe {idx}]\n");
    for step in 1..=3 + idx % 8 {
        writeln!(out, "    P{} --> P{step}[Step {step}]", step - 1).unwrap();
    }
    out
}

#[test]
#[ignore = "memory probe: run explicitly with --ignored --nocapture"]
fn layout_cache_stays_bounded_under_50_distinct_renders() {
    const RENDERS: usize = 50;
    const MAX_SVG_BYTES: u64 = 65_536;
    const RSS_DELTA_CAP: u64 = 50 * 1024 * 1024;

    let cache = tempfile::tempdir().expect("create isolated cache");
    let _guards = ["XDG_CACHE_HOME", "LOCALAPPDATA", "HOME"]
        .map(|key| jcode_env::EnvVarGuard::set(key, cache.path()));
    let before = debug_stats();
    assert_eq!(before.render_size_backend, "form-mermaid");
    let limit = before.layout_cache_limit;
    assert_eq!(limit, 32, "probe assumes LAYOUT_CACHE_MAX == 32");
    assert!(RENDERS > limit, "probe must overflow the cache");
    let rss_before = vm_rss_bytes();

    for idx in 0..RENDERS {
        match render_mermaid_untracked(&probe_diagram(idx), Some(90)) {
            RenderResult::Image { path, .. } => assert!(path.starts_with(cache.path())),
            RenderResult::Error(error) => panic!("render {idx} failed: {error}"),
        }
        // Check residency both as the cache fills and after eviction starts.
        let stats = debug_stats();
        let resident = (idx + 1).min(limit);
        assert_eq!(stats.layout_cache_entries, resident, "render {idx}");
        assert!(
            (1..=resident as u64 * MAX_SVG_BYTES).contains(&stats.layout_cache_approx_bytes),
            "render {idx}: {resident} cached SVGs account for {} bytes",
            stats.layout_cache_approx_bytes
        );
    }

    let rss_after = vm_rss_bytes();
    let stats = debug_stats();
    let memory = debug_memory_profile();
    assert_eq!(
        stats.layout_cache_misses - before.layout_cache_misses,
        RENDERS as u64,
        "each distinct diagram must miss the layout tier once"
    );
    assert_eq!(stats.layout_cache_hits, before.layout_cache_hits);
    assert_eq!(memory.layout_cache_entries, stats.layout_cache_entries);
    assert_eq!(memory.layout_cache_limit, limit);
    assert_eq!(
        memory.layout_cache_approx_bytes,
        stats.layout_cache_approx_bytes
    );
    eprintln!(
        "{RENDERS} distinct diagrams: {}/{} cached SVGs, {} bytes ({} max)",
        stats.layout_cache_entries,
        limit,
        stats.layout_cache_approx_bytes,
        limit as u64 * MAX_SVG_BYTES
    );

    if let (Some(before), Some(after)) = (rss_before, rss_after) {
        let delta = after.saturating_sub(before);
        eprintln!("Whole-process RSS: {before} -> {after} bytes (growth: {delta})");
        assert!(
            delta < RSS_DELTA_CAP,
            "RSS growth {delta} bytes exceeds {RSS_DELTA_CAP} bytes"
        );
    }
}
