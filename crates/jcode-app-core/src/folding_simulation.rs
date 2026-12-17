//! Compression-ratio simulation for tool-output folding.
//!
//! Run explicitly with:
//!   cargo test -p jcode-app-core --lib folding_simulation -- --nocapture
//!
//! Builds representative tool outputs (repetitive logs, JSON arrays, noisy
//! build logs, unique text) and measures what the fold pipeline actually
//! keeps, to keep the "fold only when it saves" contract honest.

use crate::folding::{FoldedOutput, fold_tool_output};

struct Sample {
    name: &'static str,
    output: String,
}

/// Redundant service log: identical WARN lines with a few interleaved states.
fn service_log(lines: usize) -> String {
    let mut out = String::new();
    for i in 0..lines {
        if i % 97 == 42 {
            out.push_str("ERROR health check failed, retrying\n");
        } else {
            out.push_str("WARN connection refused on port 5432, retrying\n");
        }
    }
    out
}

/// CI build log: mostly repeated framework noise plus unique paths.
fn build_log(lines: usize) -> String {
    let mut out = String::new();
    for i in 0..lines {
        if i % 40 == 0 {
            out.push_str(&format!("Compiling crate-{i} v0.1.0 (path/to/crate-{i})\n"));
        } else {
            out.push_str("warning: unused variable: `x` in this scope\n");
        }
    }
    out
}

/// Large JSON API listing: 30+ similar rows with a few latency spikes.
fn api_listing(rows: usize) -> String {
    let items: Vec<serde_json::Value> = (0..rows)
        .map(|i| {
            let latency = if i % 53 == 7 { 90_000 } else { 100 + i % 5 };
            serde_json::json!({ "id": i, "name": format!("item-{i}"), "latency_ms": latency })
        })
        .collect();
    serde_json::to_string(&items).unwrap()
}

/// ANSI-laden progress output with carriage returns. Real tools redraw far
/// faster than the underlying value changes, so each step repeats many frames.
fn progress_log(steps: usize) -> String {
    let mut out = String::new();
    for step in 0..steps {
        for _ in 0..50 {
            out.push_str(&format!(
                "\u{1b}[2K\rprogress {}/{}\u{1b}[32m ok\u{1b}[0m\n",
                step + 1,
                steps
            ));
        }
    }
    out
}

/// Incompressible: every line unique (folding must decline).
fn unique_diagnostics(lines: usize) -> String {
    (0..lines)
        .map(|i| format!("unique diagnostic payload line number {i} with content {i}x{i}\n"))
        .collect()
}

fn samples() -> Vec<Sample> {
    vec![
        Sample {
            name: "service_log 5000 lines",
            output: service_log(5000),
        },
        Sample {
            name: "build_log 3000 lines",
            output: build_log(3000),
        },
        Sample {
            name: "api_listing 400 rows",
            output: api_listing(400),
        },
        Sample {
            name: "progress_log 40 steps x50 frames",
            output: progress_log(40),
        },
        Sample {
            name: "unique_diagnostics 3000 lines",
            output: unique_diagnostics(3000),
        },
    ]
}

fn measure(sample: &Sample) -> FoldedOutput {
    // Callers already hold the shared test-env lock; re-locking here would
    // self-deadlock now that the guard is a plain non-reentrant mutex.
    let dir = std::env::temp_dir().join(format!("jcode-fold-sim-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    // fold_with_ledger is private; use the public entry with a real ledger via
    // JCODE_HOME isolation instead.
    struct HomeGuard(Option<std::ffi::OsString>);
    impl HomeGuard {
        fn new(path: &std::path::Path) -> Self {
            let previous = crate::env::var_os("JCODE_HOME");
            crate::env::set_var("JCODE_HOME", path);
            Self(previous)
        }
    }
    impl Drop for HomeGuard {
        fn drop(&mut self) {
            if let Some(previous) = self.0.take() {
                crate::env::set_var("JCODE_HOME", previous);
            } else {
                crate::env::remove_var("JCODE_HOME");
            }
        }
    }
    // Both guard branches get covered across the two tests: the ratio test
    // seeds a value (restore branch), the repetitive test starts clean after
    // that test's cleanup (remove branch).
    let _guard = HomeGuard::new(&dir);
    fold_tool_output("bash", &sample.output, false)
}

#[test]
fn fold_ratio_simulation_reports_compression() {
    let _env = crate::storage::lock_test_env();
    // measure() seeds the overlay once so the first call exercises the
    // guard's restore-previous branch; the guard restores the inherited
    // JCODE_HOME on drop instead of masking it.
    let _home = crate::env::var_os("JCODE_HOME");
    crate::env::set_var("JCODE_HOME", std::env::temp_dir());
    struct HomeRestore(Option<std::ffi::OsString>);
    impl Drop for HomeRestore {
        fn drop(&mut self) {
            match self.0.take() {
                Some(v) => crate::env::set_var("JCODE_HOME", v),
                None => crate::env::remove_var("JCODE_HOME"),
            }
        }
    }
    let _restore = HomeRestore(_home);
    println!("\n=== tool-output folding compression simulation ===");
    println!(
        "{:<32} {:>10} {:>10} {:>9} {:>7}",
        "sample", "orig B", "folded B", "ratio", "fold?"
    );
    for sample in samples() {
        let folded = measure(&sample);
        let ratio = folded.bytes_folded as f64 / folded.bytes_original.max(1) as f64;
        let pct_saved = (1.0 - ratio) * 100.0;
        println!(
            "{:<32} {:>10} {:>10} {:>8.1}% {:>6}  (saves {pct_saved:.1}%)",
            sample.name,
            folded.bytes_original,
            folded.bytes_folded,
            ratio * 100.0,
            if folded.folded { "yes" } else { "no" }
        );
    }
}

#[test]
fn repetitive_outputs_fold_and_unique_outputs_do_not() {
    let _env = crate::storage::lock_test_env();
    let service = samples().remove(0);
    let folded = measure(&service);
    assert!(folded.folded, "service log must fold");
    assert!(
        (folded.bytes_folded as f64) < 0.1 * folded.bytes_original as f64,
        "service log must compress below 10% of original, got {} -> {}",
        folded.bytes_original,
        folded.bytes_folded
    );

    let unique = samples().pop().unwrap();
    let folded = measure(&unique);
    assert!(!folded.folded, "unique text must never fold");
    assert_eq!(folded.bytes_folded, folded.bytes_original);
}
