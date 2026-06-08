//! 性能指标全线接入 — P1/P2 指标注入生产热路径
//!
//! P0: 已接入 (TtftTracker → completion, TokenEfficiency → experiment-loop)
//! P1: 本次接入 (StreamingLatency/MemStress/ConcurrentAgent)
//! P2: 本次接入 (BaselineRegression/AB Framework/E2E Chain)

use crate::performance::{
    StreamingLatencyTracker, ModelSwitchMetrics, MemoryStressMetrics,
    ConcurrentAgentMetrics, BaselineRegressionDetector, BaselineSnapshot,
    ModelABFramework, E2ELatencyChain,
    score_full_performance, FullPerformanceReport,
    TtftTracker, TokenEfficiency, IncrementalIndexMetrics,
    ExperimentLoopMetrics, RefactorSuccessMetrics,
};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

static STREAMING_TRACKER: OnceLock<Arc<std::sync::Mutex<StreamingLatencyTracker>>> = OnceLock::new();
static MODEL_SWITCH: OnceLock<Arc<std::sync::Mutex<ModelSwitchMetrics>>> = OnceLock::new();
static MEMORY_STRESS: OnceLock<Arc<std::sync::Mutex<MemoryStressMetrics>>> = OnceLock::new();
static CONCURRENT_AGENT: OnceLock<Arc<std::sync::Mutex<ConcurrentAgentMetrics>>> = OnceLock::new();
static BASELINE_DETECTOR: OnceLock<Arc<std::sync::Mutex<BaselineRegressionDetector>>> = OnceLock::new();
static AB_FRAMEWORK: OnceLock<Arc<std::sync::Mutex<ModelABFramework>>> = OnceLock::new();
static E2E_CHAIN: OnceLock<Arc<std::sync::Mutex<E2ELatencyChain>>> = OnceLock::new();
static SESSION_START: OnceLock<Instant> = OnceLock::new();

/// 初始化全部 12 指标追踪器 (P0 + P1 + P2)
pub fn init_all_metrics() {
    STREAMING_TRACKER.get_or_init(|| Arc::new(std::sync::Mutex::new(StreamingLatencyTracker::new())));
    MODEL_SWITCH.get_or_init(|| Arc::new(std::sync::Mutex::new(ModelSwitchMetrics::default())));
    MEMORY_STRESS.get_or_init(|| Arc::new(std::sync::Mutex::new(MemoryStressMetrics::default())));
    CONCURRENT_AGENT.get_or_init(|| Arc::new(std::sync::Mutex::new(ConcurrentAgentMetrics::default())));
    BASELINE_DETECTOR.get_or_init(|| Arc::new(std::sync::Mutex::new(BaselineRegressionDetector::new())));
    AB_FRAMEWORK.get_or_init(|| Arc::new(std::sync::Mutex::new(ModelABFramework::new())));
    E2E_CHAIN.get_or_init(|| Arc::new(std::sync::Mutex::new(E2ELatencyChain::new())));
    SESSION_START.get_or_init(Instant::now);
    tracing::info!("📊 All 12 performance metrics initialized (P0×5 + P1×4 + P2×3)");
}

// ── P1-6: Streaming Latency 接入点 ──────────────────────────

/// Completion Engine: 记录流式完成
pub fn record_stream_complete(total_tokens: u64, total_latency_ms: u64) {
    if let Some(t) = STREAMING_TRACKER.get() {
        t.lock().unwrap().record_stream_complete(total_tokens, total_latency_ms);
    }
}

/// Completion Engine: 记录非流式完成
pub fn record_non_stream_complete(latency_ms: u64) {
    if let Some(t) = STREAMING_TRACKER.get() {
        t.lock().unwrap().record_non_stream(latency_ms);
    }
}

/// Completion Engine: 记录单个 ITL
pub fn record_itl(itl_ms: u64) {
    if let Some(t) = STREAMING_TRACKER.get() {
        t.lock().unwrap().record_itl(itl_ms);
    }
}

// ── P1-7: Model Switch 接入点 ──────────────────────────────

/// auto_fallback.rs: 记录模型切换
pub fn record_model_switch(from: &str, to: &str, latency_ms: u64, is_fallback: bool) {
    if let Some(m) = MODEL_SWITCH.get() {
        m.lock().unwrap().record_switch(from, to, latency_ms, is_fallback);
    }
}

/// auto_fallback.rs: 记录切换失败
pub fn record_switch_failure() {
    if let Some(m) = MODEL_SWITCH.get() {
        m.lock().unwrap().record_switch_failure();
    }
}

// ── P1-8: Memory Stress 接入点 ──────────────────────────────

/// incremental_index: 索引文件后记录内存
pub fn record_memory_snapshot(total_lines: u64, memory_mb: f64) {
    if let Some(m) = MEMORY_STRESS.get() {
        m.lock().unwrap().record_snapshot(total_lines, memory_mb);
    }
}

/// 记录 GC 暂停
pub fn record_gc_pause(pause_ms: u64) {
    if let Some(m) = MEMORY_STRESS.get() {
        m.lock().unwrap().record_gc_pause(pause_ms);
    }
}

/// 设置基线
pub fn set_memory_baseline(memory_mb: f64) {
    if let Some(m) = MEMORY_STRESS.get() {
        m.lock().unwrap().baseline_mb = memory_mb;
    }
}

// ── P1-9: Concurrent Agent 接入点 ───────────────────────────

/// Agent turn 完成
pub fn record_concurrent_turn(wait_ms: u64, exec_ms: u64) {
    if let Some(c) = CONCURRENT_AGENT.get() {
        c.lock().unwrap().record_turn_completed(wait_ms, exec_ms);
    }
}

/// 限流事件
pub fn record_throttle() {
    if let Some(c) = CONCURRENT_AGENT.get() {
        c.lock().unwrap().record_throttled();
    }
}

/// 会话超时
pub fn record_session_timeout() {
    if let Some(c) = CONCURRENT_AGENT.get() {
        c.lock().unwrap().record_timeout();
    }
}

// ── P2-10: Baseline Regression 接入点 ───────────────────────

/// CI/部署时保存基线
pub fn save_performance_baseline(
    ttft: &TtftTracker,
    efficiency: &TokenEfficiency,
    index: &IncrementalIndexMetrics,
    refactor: &RefactorSuccessMetrics,
    commit_hash: &str,
) {
    let baseline = BaselineSnapshot {
        timestamp: format!("{:?}", Instant::now()),
        commit_hash: commit_hash.to_string(),
        ttft_ms: ttft.ttft_ms.load(std::sync::atomic::Ordering::Relaxed),
        itl_ms: ttft.inter_token_latency_ms(),
        tokens_per_file: efficiency.tokens_per_file(),
        index_latency_ms: index.avg_latency_ms(),
        compile_rate: refactor.compile_rate(),
        peak_memory_mb: MEMORY_STRESS.get().map_or(0.0, |m| m.lock().unwrap().peak_allocation_mb),
        concurrent_throughput: 0.0,
    };
    if let Some(d) = BASELINE_DETECTOR.get() {
        let alerts = d.lock().unwrap().detect_regression(&baseline);
        if !alerts.is_empty() {
            tracing::warn!("⚠️ Performance regression detected: {:?}", alerts);
        }
        d.lock().unwrap().save_baseline(baseline);
    }
}

// ── P2-12: E2E Latency 接入点 ──────────────────────────────

/// IDE 插件: 按键事件
pub fn e2e_on_keypress() {
    if let Some(e) = E2E_CHAIN.get() { e.lock().unwrap().on_keypress(); }
}

/// Agent: 上下文构建完成
pub fn e2e_on_context_built() {
    if let Some(e) = E2E_CHAIN.get() { e.lock().unwrap().on_context_built(); }
}

/// Completion Engine: Prompt 发送
pub fn e2e_on_prompt_sent() {
    if let Some(e) = E2E_CHAIN.get() { e.lock().unwrap().on_prompt_sent(); }
}

/// Completion Engine: 首个 token 到达
pub fn e2e_on_first_token() {
    if let Some(e) = E2E_CHAIN.get() { e.lock().unwrap().on_first_token(); }
}

/// IDE 插件: 补全渲染完成
pub fn e2e_on_rendered() {
    if let Some(e) = E2E_CHAIN.get() { e.lock().unwrap().on_completion_rendered(); }
}

// ── 综合报告 ────────────────────────────────────────────────

/// 生成 12 指标综合报告 (CI/CLI 输出)
pub fn generate_full_report(
    ttft: &TtftTracker,
    efficiency: &TokenEfficiency,
    index: &IncrementalIndexMetrics,
    loop_metrics: &ExperimentLoopMetrics,
    refactor: &RefactorSuccessMetrics,
) -> FullPerformanceReport {
    let streaming = STREAMING_TRACKER.get()
        .map(|t| t.lock().unwrap().clone())
        .unwrap_or_default();
    let model_switch = MODEL_SWITCH.get()
        .map(|m| m.lock().unwrap().clone())
        .unwrap_or_default();
    let memory = MEMORY_STRESS.get()
        .map(|m| m.lock().unwrap().clone())
        .unwrap_or_default();
    let concurrent = CONCURRENT_AGENT.get()
        .map(|c| c.lock().unwrap().clone())
        .unwrap_or_default();
    let baseline = BASELINE_DETECTOR.get()
        .map(|d| d.lock().unwrap().clone())
        .unwrap_or_else(BaselineRegressionDetector::new);
    let ab = AB_FRAMEWORK.get()
        .map(|a| a.lock().unwrap().clone())
        .unwrap_or_else(ModelABFramework::new);
    let e2e = E2E_CHAIN.get()
        .map(|e| e.lock().unwrap().clone())
        .unwrap_or_else(E2ELatencyChain::new);
    let session_duration = SESSION_START.get().map_or(Duration::default(), |s| s.elapsed());

    score_full_performance(
        ttft, efficiency, index, loop_metrics, refactor,
        &streaming, &model_switch, &memory, &concurrent,
        &baseline, &ab, &e2e, session_duration,
    )
}

/// P1: 生成 streaming 对比报告
pub fn streaming_report() -> Option<crate::performance::StreamingLatencyReport> {
    STREAMING_TRACKER.get().map(|t| t.lock().unwrap().summarize())
}

/// P2: 获取 E2E 延迟分解
pub fn e2e_breakdown() -> Option<crate::performance::E2ELatencyBreakdown> {
    E2E_CHAIN.get().map(|e| e.lock().unwrap().breakdown())
}

/// 一键打印性能报告
pub fn print_full_report() -> String {
    let streaming = STREAMING_TRACKER.get().map(|t| t.lock().unwrap().summarize());
    let model_switch = MODEL_SWITCH.get().map(|m| {
        let m = m.lock().unwrap();
        (m.total_switches, m.avg_switch_latency_ms(), m.switch_success_rate())
    });
    let memory = MEMORY_STRESS.get().map(|m| {
        let m = m.lock().unwrap();
        (m.at_250k_lines_mb, m.peak_allocation_mb, m.is_production_ready_250k())
    });
    let concurrent = CONCURRENT_AGENT.get().map(|c| {
        let session = SESSION_START.get().map_or(Duration::from_secs(1), |s| s.elapsed());
        let c = c.lock().unwrap();
        (c.total_turns_executed, c.avg_wait_time_ms(), c.throughput_tps(session))
    });
    let e2e = E2E_CHAIN.get().map(|e| e.lock().unwrap().breakdown());

    let mut buf = String::new();
    // 🔥 MultiClientCache: 三客户端共享前缀命中率
    let cache_health = crate::multi_client_cache::cache_health();

    let mut buf = String::new();
    buf.push_str("\n========== CarpAI 14-Dimension Performance Report ==========\n\n");

    // 🔥 Cache dimension (new)
    buf.push_str("── Cache: Multi-Client KV Prefix ──\n");
    buf.push_str(&format!("  Hit rate: {:.1}% ({}/{}) | Cross-client: {:.1}%\n",
        cache_health.hit_rate * 100.0,
        cache_health.total_hits,
        cache_health.total_requests,
        cache_health.cross_client_hit_rate() * 100.0,
    ));
    buf.push_str(&format!("  Active slots: {} | Status: {:?}\n",
        cache_health.active_slots,
        cache_health.status,
    ));
    buf.push('\n');

    // P0
    buf.push_str("── P0: Core Benchmarks ──\n");
    if let Some(ref s) = streaming {
        buf.push_str(&format!("  Streaming requests: {}, Non-streaming: {}\n",
            s.stream_requests, s.non_stream_requests));
        buf.push_str(&format!("  Avg ITL: {:.1}ms, Streaming speedup: {:.1}x\n",
            s.avg_stream_itl_ms, s.speedup));
    }

    // P1
    buf.push_str("── P1: Advanced Metrics ──\n");
    if let Some((switches, lat, rate)) = model_switch {
        buf.push_str(&format!("  Model switches: {}, Avg latency: {:.1}ms, Success rate: {:.1}%\n",
            switches, lat, rate * 100.0));
    }
    if let Some((mem250k, peak, ready)) = memory {
        buf.push_str(&format!("  Memory@250K: {:.0}MB, Peak: {:.0}MB, Ready: {}\n",
            mem250k, peak, ready));
    }
    if let Some((turns, wait, tps)) = concurrent {
        buf.push_str(&format!("  Concurrent turns: {}, Avg wait: {:.1}ms, TPS: {:.1}\n",
            turns, wait, tps));
    }

    // P2
    buf.push_str("── P2: Continuous Tracking ──\n");
    if let Some(e2e) = e2e {
        buf.push_str(&format!(
            "  E2E latency: {}ms (context={}ms, network={}ms, model={}ms, render={}ms)\n",
            e2e.total_ms, e2e.context_build_ms, e2e.network_rtt_ms,
            e2e.model_think_ms, e2e.render_ms
        ));
    }

    buf.push_str("\n============================================================\n");
    buf
}

impl Drop for StreamingLatencyTracker {
    fn drop(&mut self) {}
}
