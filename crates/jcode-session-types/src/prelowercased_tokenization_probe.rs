//! Ignored optimized CPU/allocation probe. Run with:
//! justrust test -p jcode-session-types --release tokenization_probe -- --ignored --nocapture
#[cfg(target_os = "linux")]
use super::*;
#[cfg(target_os = "linux")]
use std::hint::black_box;
#[cfg(target_os = "linux")]
use std::time::Instant;

#[global_allocator]
static ALLOCATOR: jcode_alloc_counter::CountingAllocator = jcode_alloc_counter::CountingAllocator;

#[cfg(target_os = "linux")]
fn optimized(text: &str) -> Vec<String> {
    tokenize_prelowercased_session_search_text(&text.to_lowercase())
}

#[cfg(target_os = "linux")]
fn thread_cpu_ns() -> u128 {
    jcode_sys::thread_cpu_time()
        .expect("clock_gettime")
        .as_nanos()
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "optimized CPU/allocation probe"]
fn tokenization_probe() {
    assert!(!cfg!(debug_assertions), "run --release");
    let cases = [
        ("small-ascii", "Find alpha ALPHA and beta 42".to_owned()),
        (
            "small-unicode",
            "ΟΣ ΟΣΑ İSTANBUL É e\u{301} Straße".to_owned(),
        ),
        (
            "many-tokens",
            (0..2000).map(|i| format!("Token{i} ")).collect(),
        ),
        (
            "large-ascii",
            "THE alpha ALPHA beta 123 gamma delta ".repeat(4000),
        ),
        (
            "large-unicode",
            "ΟΣ ΟΣΑ İSTANBUL É e\u{301} Straße 中文 ".repeat(4000),
        ),
    ];
    for (name, text) in cases {
        assert_eq!(legacy(&text), optimized(&text));
        let mut allocations = Vec::new();
        for f in [legacy as fn(&str) -> Vec<String>, optimized] {
            let (result, c) = jcode_alloc_counter::count_thread(|| f(&text));
            let counts = (c.calls as usize, c.bytes as usize);
            black_box(result);
            allocations.push(counts);
        }
        assert!(allocations[1].0 <= allocations[0].0);
        assert!(allocations[1].1 <= allocations[0].1);
        let iterations = (500_000 / text.len().max(1)).clamp(8, 5000);
        let mut samples = [Vec::new(), Vec::new()];
        let mut cpu_samples = [Vec::new(), Vec::new()];
        for round in 0..15 {
            for slot in 0..2 {
                let index = (round + slot) % 2;
                let f = [legacy as fn(&str) -> Vec<String>, optimized][index];
                let start = Instant::now();
                let cpu_start = thread_cpu_ns();
                for _ in 0..iterations {
                    black_box(f(black_box(&text)));
                }
                let cpu_elapsed = thread_cpu_ns() - cpu_start;
                samples[index].push(start.elapsed().as_nanos() / iterations as u128);
                cpu_samples[index].push(cpu_elapsed / iterations as u128);
            }
        }
        for times in &mut samples {
            times.sort_unstable();
        }
        for times in &mut cpu_samples {
            times.sort_unstable();
        }
        println!(
            "{name}: median thread CPU ns legacy={} optimized={} ratio={:.3}; median wall ns legacy={} optimized={} ratio={:.3}, allocations/bytes {:?} -> {:?}",
            cpu_samples[0][7],
            cpu_samples[1][7],
            cpu_samples[1][7] as f64 / cpu_samples[0][7] as f64,
            samples[0][7],
            samples[1][7],
            samples[1][7] as f64 / samples[0][7] as f64,
            allocations[0],
            allocations[1]
        );
    }
}
