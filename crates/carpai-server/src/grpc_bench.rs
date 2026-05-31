//! gRPC Stress Test Tool — P1: Server Layer Verification
//!
//! Concurrent load testing for carpai-server's gRPC endpoints.
//! Measures throughput, latency percentiles, and error rate.
//!
//! Usage: cargo run --bin grpc_bench -- --target http://localhost:50051 --concurrency 32 --duration 30

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Benchmark configuration
#[derive(Debug, Clone)]
pub struct GrpcBenchConfig {
    /// gRPC server address (e.g. http://localhost:50051)
    pub target: String,
    /// Number of concurrent clients
    pub concurrency: usize,
    /// Test duration in seconds
    pub duration_secs: u64,
    /// Requests per second per client (0 = unlimited)
    pub rate_limit: u64,
    /// Warmup duration in seconds
    pub warmup_secs: u64,
}

impl Default for GrpcBenchConfig {
    fn default() -> Self {
        Self {
            target: "http://localhost:50051".into(),
            concurrency: 16,
            duration_secs: 30,
            rate_limit: 0,
            warmup_secs: 5,
        }
    }
}

/// Aggregated benchmark results
#[derive(Debug, Clone)]
pub struct GrpcBenchResult {
    pub total_requests: u64,
    pub successful: u64,
    pub failed: u64,
    pub requests_per_second: f64,
    pub latency_p50_ms: f64,
    pub latency_p95_ms: f64,
    pub latency_p99_ms: f64,
    pub latency_avg_ms: f64,
    pub latency_min_ms: u64,
    pub latency_max_ms: u64,
    pub error_rate: f64,
}

/// Run a gRPC stress test with the given runner function.
///
/// The runner receives a client index and should execute one request,
/// returning the latency in microseconds.
pub async fn run_stress_test(
    config: GrpcBenchConfig,
    runner: impl Fn(usize) -> Result<u64, String> + Send + Sync + Clone + 'static,
) -> GrpcBenchResult {
    let total_requests = Arc::new(AtomicU64::new(0));
    let successful = Arc::new(AtomicU64::new(0));
    let failed = Arc::new(AtomicU64::new(0));
    let latency_samples = Arc::new(tokio::sync::Mutex::new(Vec::with_capacity(100_000)));
    let start = Instant::now();
    let deadline = start + Duration::from_secs(config.duration_secs + config.warmup_secs);
    let is_warmup = Arc::new(AtomicU64::new(1)); // 1 = warmup, 0 = measuring

    // Spawn concurrent clients
    let mut handles = Vec::new();
    for client_id in 0..config.concurrency {
        let total = total_requests.clone();
        let ok = successful.clone();
        let err_count = failed.clone();
        let latencies = latency_samples.clone();
        let warmup = is_warmup.clone();
        let runner = Arc::new(runner.clone());
        let deadline = deadline;

        handles.push(tokio::spawn(async move {
            while Instant::now() < deadline {
                let req_start = Instant::now();

                match runner(client_id) {
                    Ok(_) => {
                        let elapsed_us = req_start.elapsed().as_micros() as u64;
                        ok.fetch_add(1, Ordering::Relaxed);
                        if warmup.load(Ordering::Relaxed) == 0 {
                            latencies.lock().await.push(elapsed_us);
                        }
                    }
                    Err(_) => {
                        err_count.fetch_add(1, Ordering::Relaxed);
                    }
                }
                total.fetch_add(1, Ordering::Relaxed);

                // Rate limiting
                if config.rate_limit > 0 {
                    tokio::time::sleep(Duration::from_secs_f64(
                        1.0 / config.rate_limit as f64,
                    ))
                    .await;
                }
            }
            // End warmup after warmup period
            if let Some(warmup_end) = start.checked_add(Duration::from_secs(config.warmup_secs)) {
                if Instant::now() >= warmup_end {
                    warmup.store(0, Ordering::Relaxed);
                }
            }
        }));
    }

    // Wait for all clients to finish
    for h in handles {
        let _ = h.await;
    }

    let elapsed = start.elapsed().as_secs_f64().max(0.001);
    let total = total_requests.load(Ordering::Relaxed);
    let ok_count = successful.load(Ordering::Relaxed);
    let err_count = failed.load(Ordering::Relaxed);
    let mut latencies_vec = latency_samples.lock().await.clone();
    latencies_vec.sort_unstable();

    let avg = if latencies_vec.is_empty() {
        0.0
    } else {
        latencies_vec.iter().sum::<u64>() as f64 / latencies_vec.len() as f64 / 1000.0
    };

    let p50 = percentile_us(&latencies_vec, 0.50);
    let p95 = percentile_us(&latencies_vec, 0.95);
    let p99 = percentile_us(&latencies_vec, 0.99);
    let min = latencies_vec.first().copied().unwrap_or(0);
    let max = latencies_vec.last().copied().unwrap_or(0);

    GrpcBenchResult {
        total_requests: total,
        successful: ok_count,
        failed: err_count,
        requests_per_second: total as f64 / elapsed,
        latency_p50_ms: p50 as f64 / 1000.0,
        latency_p95_ms: p95 as f64 / 1000.0,
        latency_p99_ms: p99 as f64 / 1000.0,
        latency_avg_ms: avg,
        latency_min_ms: min / 1000,
        latency_max_ms: max / 1000,
        error_rate: if total > 0 { err_count as f64 / total as f64 } else { 0.0 },
    }
}

fn percentile_us(sorted: &[u64], p: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = ((sorted.len() as f64) * p).ceil() as usize;
    let idx = idx.min(sorted.len()).saturating_sub(1);
    sorted[idx]
}

/// Print benchmark results in a human-readable format
pub fn print_results(result: &GrpcBenchResult) {
    println!();
    println!("═══════════════════════════════════════════");
    println!("  gRPC Stress Test Results");
    println!("═══════════════════════════════════════════");
    println!("  Total Requests:     {:>10}", result.total_requests);
    println!("  Successful:         {:>10}", result.successful);
    println!("  Failed:             {:>10}", result.failed);
    println!("  Requests/sec:       {:>10.1}", result.requests_per_second);
    println!("  Error Rate:         {:>9.2}%", result.error_rate * 100.0);
    println!("───────────────────────────────────────────");
    println!("  Latency (ms):");
    println!("    Avg:              {:>10.1}", result.latency_avg_ms);
    println!("    P50:              {:>10.1}", result.latency_p50_ms);
    println!("    P95:              {:>10.1}", result.latency_p95_ms);
    println!("    P99:              {:>10.1}", result.latency_p99_ms);
    println!("    Min:              {:>10}", result.latency_min_ms);
    println!("    Max:              {:>10}", result.latency_max_ms);
    println!("═══════════════════════════════════════════");

    // Quick pass/fail assessment
    if result.error_rate > 0.01 {
        println!("  ⚠️  WARNING: Error rate > 1% — investigate failures");
    } else if result.error_rate > 0.0 {
        println!("  ⚡ OK: Some errors (<1%), acceptable for load");
    } else {
        println!("  ✅ PASS: Zero errors under load");
    }

    if result.latency_p95_ms > 1000.0 {
        println!("  ⚠️  WARNING: P95 latency > 1s — consider scaling");
    } else if result.latency_p95_ms > 500.0 {
        println!("  ⚡ FAIR: P95 latency {:.0}ms, acceptable", result.latency_p95_ms);
    } else {
        println!("  ✅ FAST: P95 latency < 500ms");
    }
    println!();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_stress_test_basic() {
        let config = GrpcBenchConfig {
            concurrency: 2,
            duration_secs: 1,
            warmup_secs: 0,
            ..Default::default()
        };

        let result = run_stress_test(config, |_client_id| Ok(100)).await;
        assert!(result.total_requests > 0);
        assert_eq!(result.failed, 0);
        assert!(result.requests_per_second > 0.0);
    }

    #[tokio::test]
    async fn test_stress_test_with_errors() {
        let config = GrpcBenchConfig {
            concurrency: 2,
            duration_secs: 1,
            warmup_secs: 0,
            ..Default::default()
        };

        let call_count = std::sync::atomic::AtomicU32::new(0);
        let result = run_stress_test(config, move |_| {
            let count = call_count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if count % 3 == 0 {
                Err("injected error".into())
            } else {
                Ok(200)
            }
        })
        .await;

        assert!(result.failed > 0);
        assert!(result.error_rate > 0.0);
    }

    #[test]
    fn test_percentile_empty() {
        assert_eq!(percentile_us(&[], 0.5), 0);
    }

    #[test]
    fn test_percentile_single() {
        assert_eq!(percentile_us(&[100], 0.5), 100);
    }

    #[test]
    fn test_percentile_multi() {
        let data: Vec<u64> = (0..100).collect();
        assert_eq!(percentile_us(&data, 0.50), 49);
        assert_eq!(percentile_us(&data, 0.95), 94);
        assert_eq!(percentile_us(&data, 0.99), 98);
    }
}
