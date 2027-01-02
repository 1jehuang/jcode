//! Standalone startup benchmark: JUSTRUST ... --test mobile_http_startup_probe.
//! Run this executable directly in fresh processes with MOBILE_HTTP_MODE=two|shared.
//! CPU and allocation passes are separate: MOBILE_HTTP_COUNT=1 enables counting.
#[cfg(target_os = "linux")]
use std::hint::black_box;
#[cfg(target_os = "linux")]
use std::time::Instant;

#[global_allocator]
static ALLOCATOR: jcode_alloc_counter::CountingAllocator = jcode_alloc_counter::CountingAllocator;

#[cfg(target_os = "linux")]
fn cpu_ns() -> u64 {
    jcode_sys::thread_cpu_time().expect("cpu clock").as_nanos() as u64
}

#[test]
#[ignore = "explicit optimized startup CPU/allocation probe"]
#[cfg(target_os = "linux")]
fn mobile_http_startup_probe() {
    let mode = jcode_env::var("MOBILE_HTTP_MODE").unwrap_or_else(|_| "shared".into());
    let count = jcode_env::var_os("MOBILE_HTTP_COUNT").is_some();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _guard = runtime.enter();
    if count {
        jcode_alloc_counter::start_global();
    }
    let cpu = cpu_ns();
    let wall = Instant::now();
    // Exactly the old two constructors versus the new OnceLock initializer and
    // two owned handles. The retained third handle models the static owner.
    let first = reqwest::Client::new();
    let (sync, runner) = if mode == "two" {
        (first.clone(), reqwest::Client::new())
    } else {
        (first.clone(), first.clone())
    };
    black_box((&sync, &runner));
    let startup_wall_ns = wall.elapsed().as_nanos();
    let startup_cpu_ns = cpu_ns() - cpu;
    let startup = jcode_alloc_counter::stop_global();
    let (bytes, calls) = (startup.bytes, startup.calls);
    // Warm identical work: the loops already retain their handles. Build their
    // normal per-request auth and timeout, without performing network I/O.
    if count {
        jcode_alloc_counter::start_global();
    }
    let cpu = cpu_ns();
    for _ in 0..10_000 {
        black_box(
            sync.get("http://127.0.0.1/mobile/sessions")
                .bearer_auth("sync-key")
                .timeout(std::time::Duration::from_secs(30))
                .build()
                .unwrap(),
        );
        black_box(
            runner
                .post("http://127.0.0.1/mobile/commands/claim-local")
                .bearer_auth("runner-key")
                .timeout(std::time::Duration::from_secs(30))
                .json(&serde_json::json!({"machine":"test", "sessions":[]}))
                .build()
                .unwrap(),
        );
    }
    let warm_cpu_ns = cpu_ns() - cpu;
    let warm = jcode_alloc_counter::stop_global();
    println!(
        "mobile_http mode={mode} counted={count} startup_cpu_ns={startup_cpu_ns} startup_wall_ns={startup_wall_ns} startup_bytes={bytes} startup_calls={calls} warm_cpu_ns={warm_cpu_ns} warm_bytes={} warm_calls={}",
        warm.bytes, warm.calls
    );
}
