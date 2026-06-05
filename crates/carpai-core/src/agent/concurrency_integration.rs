//! 并发优化器集成 (carpai-core 版)
//!
//! 将 ConcurrencyOptimizer 集成到 Agent 的 turn 执行循环中。

use crate::performance::concurrency::{ConcurrencyOptimizer, ConcurrencyStats, RequestPriority};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

static CONCURRENCY_OPT: std::sync::OnceLock<Arc<ConcurrencyOptimizer>> = std::sync::OnceLock::new();
static CONCURRENCY_ENABLED: AtomicBool = AtomicBool::new(true);

pub fn init_concurrency_optimizer() {
    let opt = ConcurrencyOptimizer::new(500.0);
    let _ = CONCURRENCY_OPT.set(Arc::new(opt));
}

pub fn concurrency_optimizer() -> Option<&'static Arc<ConcurrencyOptimizer>> {
    CONCURRENCY_OPT.get()
}

pub fn set_concurrency_enabled(enabled: bool) {
    CONCURRENCY_ENABLED.store(enabled, Ordering::Release);
}

pub fn is_concurrency_enabled() -> bool {
    CONCURRENCY_ENABLED.load(Ordering::Acquire)
}

pub async fn wrap_api_call<F, Fut, T>(
    prompt: &str,
    priority: RequestPriority,
    f: F,
) -> Result<T, String>
where
    F: FnOnce() -> Fut + Send,
    Fut: std::future::Future<Output = Result<T, String>> + Send,
    T: Send + serde::Serialize + serde::de::DeserializeOwned + 'static,
{
    if !is_concurrency_enabled() {
        return f().await;
    }
    match concurrency_optimizer() {
        Some(o) => o
            .execute(prompt, priority, || async {
                f().await.map_err(|e| anyhow::anyhow!(e))
            })
            .await
            .map_err(|e| e.to_string()),
        None => f().await,
    }
}

pub fn should_parallelize(is_readonly: bool, current_parallel: usize) -> bool {
    is_concurrency_enabled() && is_readonly && current_parallel < 10
}

pub async fn get_concurrency_stats() -> ConcurrencyStats {
    match concurrency_optimizer() {
        Some(o) => o.stats().await,
        None => ConcurrencyStats::default(),
    }
}

pub async fn concurrency_tune_loop() {
    loop {
        tokio::time::sleep(Duration::from_secs(30)).await;
        if let Some(optimizer) = concurrency_optimizer() {
            optimizer.tune().await;
        }
    }
}

pub fn bind_to_agent() {
    if CONCURRENCY_OPT.get().is_none() {
        init_concurrency_optimizer();
    }
    set_concurrency_enabled(true);
    tracing::info!("Concurrency optimizer bound to agent loop");
}

pub fn priority_for_tool(tool_name: &str) -> RequestPriority {
    match tool_name {
        "read" | "glob" | "grep" | "ls" => RequestPriority::Low,
        "edit" | "write" | "create" => RequestPriority::High,
        "bash" | "run" => RequestPriority::Medium,
        "review" | "think" => RequestPriority::Urgent,
        _ => RequestPriority::Medium,
    }
}
