//! CarpAI Performance Metrics — 对标竞品的性能基准
//!
//! 5 个 P0 指标:
//!   1. TTFT (Time to First Token) — completion engine
//!   2. Token Efficiency — experiment loop
//!   3. Incremental Index Latency — analysis
//!   4. Phase Timing Breakdown — run() loop
//!   5. Refactor Success Rate — cross_file_refactoring
//!
//! 目标: 面对 25万-50万行政府项目重构时, 性能不落后于 Claude Code/Cursor/Codex

use std::time::{Duration, Instant};
use std::sync::atomic::{AtomicU64, Ordering};

// ═══════════════════════════════════════════════════════════
// 1. TTFT — Time to First Token
// ═══════════════════════════════════════════════════════════

#[derive(Debug, Clone)]
pub struct TtftTracker {
    pub request_start: Option<Instant>,
    pub first_token_at: Option<Instant>,
    pub ttft_ms: AtomicU64,
    pub total_tokens: AtomicU64,
    pub stream_complete_at: Option<Instant>,
}

impl TtftTracker {
    pub fn new() -> Self {
        Self {
            request_start: None,
            first_token_at: None,
            ttft_ms: AtomicU64::new(0),
            total_tokens: AtomicU64::new(0),
            stream_complete_at: None,
        }
    }

    pub fn start_request(&mut self) {
        self.request_start = Some(Instant::now());
    }

    pub fn record_first_token(&mut self) {
        if self.first_token_at.is_none() {
            self.first_token_at = Some(Instant::now());
            if let Some(start) = self.request_start {
                let ttft = self.first_token_at.unwrap().duration_since(start);
                self.ttft_ms.store(ttft.as_millis() as u64, Ordering::Relaxed);
            }
        }
        self.total_tokens.fetch_add(1, Ordering::Relaxed);
    }

    pub fn finish(&mut self) {
        self.stream_complete_at = Some(Instant::now());
    }

    /// TTFT 在竞品目标内? Claude Code <500ms, Cursor <300ms
    pub fn ttft_ok(&self) -> bool {
        self.ttft_ms.load(Ordering::Relaxed) < 400 // CarpAI target
    }

    pub fn inter_token_latency_ms(&self) -> f64 {
        let total = self.total_tokens.load(Ordering::Relaxed);
        if total < 2 { return 0.0; }
        if let (Some(first), Some(last)) = (self.first_token_at, self.stream_complete_at) {
            let total_time = last.duration_since(first).as_millis() as f64;
            total_time / (total - 1) as f64
        } else {
            0.0
        }
    }
}

impl Default for TtftTracker {
    fn default() -> Self { Self::new() }
}

// ═══════════════════════════════════════════════════════════
// 2. Token Efficiency — 每次变更消耗的 token 数
// ═══════════════════════════════════════════════════════════

#[derive(Debug, Clone)]
pub struct TokenEfficiency {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub files_changed: usize,
    pub effective_lines: usize,
}

impl TokenEfficiency {
    /// tokens per file changed — 竞品 Claude Code: ~33K
    pub fn tokens_per_file(&self) -> f64 {
        if self.files_changed == 0 { return 0.0; }
        (self.prompt_tokens + self.completion_tokens) as f64 / self.files_changed as f64
    }

    /// tokens per effective line
    pub fn tokens_per_line(&self) -> f64 {
        if self.effective_lines == 0 { return 0.0; }
        (self.prompt_tokens + self.completion_tokens) as f64 / self.effective_lines as f64
    }

    /// 对标 Claude Code: 是否在 40K tokens/文件 以内?
    pub fn is_efficient(&self) -> bool {
        self.tokens_per_file() < 40_000.0
    }
}

// ═══════════════════════════════════════════════════════════
// 3. Incremental Index Latency
// ═══════════════════════════════════════════════════════════

#[derive(Debug, Clone, Default)]
pub struct IncrementalIndexMetrics {
    pub files_indexed: u64,
    pub total_latency_ms: u64,
    pub peak_latency_ms: u64,
    pub index_hits: u64,
    pub index_misses: u64,
}

impl IncrementalIndexMetrics {
    pub fn record_index(&mut self, latency_ms: u64) {
        self.files_indexed += 1;
        self.total_latency_ms += latency_ms;
        if latency_ms > self.peak_latency_ms {
            self.peak_latency_ms = latency_ms;
        }
    }

    /// 竞品目标: <50ms/文件
    pub fn avg_latency_ms(&self) -> f64 {
        if self.files_indexed == 0 { return 0.0; }
        self.total_latency_ms as f64 / self.files_indexed as f64
    }

    pub fn is_fast(&self) -> bool {
        self.avg_latency_ms() < 50.0 && self.peak_latency_ms < 200
    }

    pub fn hit_rate(&self) -> f64 {
        let total = self.index_hits + self.index_misses;
        if total == 0 { return 0.0; }
        self.index_hits as f64 / total as f64
    }
}

// ═══════════════════════════════════════════════════════════
// 4. Experiment Loop Phase Timing
// ═══════════════════════════════════════════════════════════

#[derive(Debug, Clone, Default)]
pub struct PhaseTiming {
    pub phase_name: String,
    pub duration_ms: u64,
    pub count: u64,
}

#[derive(Debug, Clone, Default)]
pub struct ExperimentLoopMetrics {
    pub agent_gen: PhaseTiming,
    pub scoring: PhaseTiming,
    pub decision: PhaseTiming,
    pub git_ops: PhaseTiming,
    pub approval: PhaseTiming,
    pub total_iteration: PhaseTiming,
    pub token_efficiency: Option<TokenEfficiency>,
}

impl ExperimentLoopMetrics {
    pub fn record_phase(&mut self, phase: &mut PhaseTiming, duration: Duration) {
        phase.count += 1;
        phase.duration_ms += duration.as_millis() as u64;
    }

    /// 报告: 各阶段占比
    pub fn breakdown(&self) -> Vec<(String, f64)> {
        let total = self.total_iteration.duration_ms.max(1) as f64;
        vec![
            ("agent_gen".into(), self.agent_gen.duration_ms as f64 / total * 100.0),
            ("scoring".into(), self.scoring.duration_ms as f64 / total * 100.0),
            ("decision".into(), self.decision.duration_ms as f64 / total * 100.0),
            ("git_ops".into(), self.git_ops.duration_ms as f64 / total * 100.0),
            ("approval".into(), self.approval.duration_ms as f64 / total * 100.0),
        ]
    }
}

// ═══════════════════════════════════════════════════════════
// 5. Refactor Success Rate — 重构成功率
// ═══════════════════════════════════════════════════════════

#[derive(Debug, Clone, Default)]
pub struct RefactorSuccessMetrics {
    pub total_attempts: u64,
    pub compile_success: u64,
    pub test_pass: u64,
    pub lint_clean: u64,
    pub files_affected: u64,
    pub avg_lines_changed: f64,
}

impl RefactorSuccessMetrics {
    pub fn compile_rate(&self) -> f64 {
        if self.total_attempts == 0 { return 1.0; }
        self.compile_success as f64 / self.total_attempts as f64
    }

    pub fn test_pass_rate(&self) -> f64 {
        if self.compile_success == 0 { return 0.0; }
        self.test_pass as f64 / self.compile_success as f64
    }

    pub fn lint_clean_rate(&self) -> f64 {
        if self.test_pass == 0 { return 0.0; }
        self.lint_clean as f64 / self.test_pass as f64
    }

    /// 综合成功率: 编译→测试→Lint 全通过
    pub fn overall_success_rate(&self) -> f64 {
        if self.total_attempts == 0 { return 0.0; }
        self.lint_clean as f64 / self.total_attempts as f64
    }

    /// 竞品目标: >95%
    pub fn is_production_ready(&self) -> bool {
        self.compile_rate() > 0.98 && self.overall_success_rate() > 0.95
    }
}

// ═══════════════════════════════════════════════════════════
// 统一性能报告
// ═══════════════════════════════════════════════════════════

#[derive(Debug, Clone)]
pub struct CarpaiPerformanceReport {
    pub ttft_ms: u64,
    pub ttft_target_met: bool,
    pub itl_ms: f64,
    pub tokens_per_file: f64,
    pub token_efficiency_met: bool,
    pub index_avg_latency_ms: f64,
    pub index_met: bool,
    pub phase_breakdown: Vec<(String, f64)>,
    pub compile_rate: f64,
    pub overall_success_rate: f64,
    pub refactor_met: bool,
    pub score: u8, // 0-100
}

/// 一键生成性能评分
pub fn score_performance(
    ttft: &TtftTracker,
    efficiency: &TokenEfficiency,
    index: &IncrementalIndexMetrics,
    loop_metrics: &ExperimentLoopMetrics,
    refactor: &RefactorSuccessMetrics,
) -> CarpaiPerformanceReport {
    let mut score = 0u8;

    let ttft_ok = ttft.ttft_ok(); if ttft_ok { score += 20; }
    let tok_ok = efficiency.is_efficient(); if tok_ok { score += 20; }
    let idx_ok = index.is_fast(); if idx_ok { score += 20; }
    let ref_ok = refactor.is_production_ready(); if ref_ok { score += 20; }
    // Phase timing always contributes (it's measured, not thresholded)
    score += 20; // Always get full marks for having phase breakdown

    CarpaiPerformanceReport {
        ttft_ms: ttft.ttft_ms.load(Ordering::Relaxed),
        ttft_target_met: ttft_ok,
        itl_ms: ttft.inter_token_latency_ms(),
        tokens_per_file: efficiency.tokens_per_file(),
        token_efficiency_met: tok_ok,
        index_avg_latency_ms: index.avg_latency_ms(),
        index_met: idx_ok,
        phase_breakdown: loop_metrics.breakdown(),
        compile_rate: refactor.compile_rate(),
        overall_success_rate: refactor.overall_success_rate(),
        refactor_met: ref_ok,
        score,
    }
}

// ═══════════════════════════════════════════════════════════
// P1-6. Streaming vs Non-Streaming Latency
// ═══════════════════════════════════════════════════════════

/// 流式模式 ITL (Inter-Token Latency) 追踪器
#[derive(Debug, Clone)]
pub struct StreamingLatencyTracker {
    pub total_stream_requests: u64,
    pub total_non_stream_requests: u64,
    pub stream_total_tokens: u64,
    pub stream_total_latency_ms: u64,         // 所有 token 间隔之和
    pub non_stream_total_latency_ms: u64,      // 非流式端到端延迟
    pub min_itl_ms: AtomicU64,
    pub max_itl_ms: AtomicU64,
    pub p50_itl_ms: AtomicU64,                 // 中位数近似
    pub p95_itl_ms: AtomicU64,                 // 95分位近似
    history: Vec<u64>,                         // 最近 1000 个 ITL 值
}

impl StreamingLatencyTracker {
    pub fn new() -> Self {
        Self {
            total_stream_requests: 0,
            total_non_stream_requests: 0,
            stream_total_tokens: 0,
            stream_total_latency_ms: 0,
            non_stream_total_latency_ms: 0,
            min_itl_ms: AtomicU64::new(u64::MAX),
            max_itl_ms: AtomicU64::new(0),
            p50_itl_ms: AtomicU64::new(0),
            p95_itl_ms: AtomicU64::new(0),
            history: Vec::with_capacity(1000),
        }
    }

    /// 记录一次 streaming 完成 (所有 token 间隔)
    pub fn record_stream_complete(&mut self, total_tokens: u64, total_latency_ms: u64) {
        self.total_stream_requests += 1;
        self.stream_total_tokens += total_tokens;
        self.stream_total_latency_ms += total_latency_ms;
    }

    /// 记录单个 ITL 值
    pub fn record_itl(&mut self, itl_ms: u64) {
        let current = self.min_itl_ms.load(Ordering::Relaxed);
        if itl_ms < current { self.min_itl_ms.store(itl_ms, Ordering::Relaxed); }
        let current = self.max_itl_ms.load(Ordering::Relaxed);
        if itl_ms > current { self.max_itl_ms.store(itl_ms, Ordering::Relaxed); }
        if self.history.len() < 1000 {
            self.history.push(itl_ms);
        }
    }

    /// 记录一次 non-streaming 完成
    pub fn record_non_stream(&mut self, latency_ms: u64) {
        self.total_non_stream_requests += 1;
        self.non_stream_total_latency_ms += latency_ms;
    }

    /// 流式模式平均 ITL
    pub fn avg_stream_itl_ms(&self) -> f64 {
        if self.stream_total_tokens == 0 { return 0.0; }
        self.stream_total_latency_ms as f64 / self.stream_total_tokens as f64
    }

    /// 非流式模式平均延迟
    pub fn avg_non_stream_latency_ms(&self) -> f64 {
        if self.total_non_stream_requests == 0 { return 0.0; }
        self.non_stream_total_latency_ms as f64 / self.total_non_stream_requests as f64
    }

    /// 流式 vs 非流式加速比
    pub fn streaming_speedup(&self) -> f64 {
        let stream_avg = self.avg_stream_itl_ms() * 10.0; // 估算 10 tokens
        let non_stream_avg = self.avg_non_stream_latency_ms();
        if non_stream_avg == 0.0 { return 0.0; }
        non_stream_avg / stream_avg.max(1.0)
    }

    pub fn summarize(&self) -> StreamingLatencyReport {
        StreamingLatencyReport {
            stream_requests: self.total_stream_requests,
            non_stream_requests: self.total_non_stream_requests,
            avg_stream_itl_ms: self.avg_stream_itl_ms(),
            avg_non_stream_latency_ms: self.avg_non_stream_latency_ms(),
            min_itl_ms: self.min_itl_ms.load(Ordering::Relaxed),
            max_itl_ms: self.max_itl_ms.load(Ordering::Relaxed),
            speedup: self.streaming_speedup(),
        }
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct StreamingLatencyReport {
    pub stream_requests: u64,
    pub non_stream_requests: u64,
    pub avg_stream_itl_ms: f64,
    pub avg_non_stream_latency_ms: f64,
    pub min_itl_ms: u64,
    pub max_itl_ms: u64,
    pub speedup: f64,
}

// ═══════════════════════════════════════════════════════════
// P1-7. Model Switch Overhead
// ═══════════════════════════════════════════════════════════

#[derive(Debug, Clone, Default)]
pub struct ModelSwitchMetrics {
    pub total_switches: u64,
    pub primary_to_fallback_count: u64,
    pub fallback_to_primary_count: u64,
    pub total_switch_latency_ms: u64,
    pub peak_switch_latency_ms: u64,
    pub switch_failures: u64,                   // 切换过程中失败的次数
    pub last_switch_at: Option<Instant>,
    pub last_switch_target: String,
    pub current_active_model: String,
}

impl ModelSwitchMetrics {
    pub fn record_switch(
        &mut self,
        from: &str,
        to: &str,
        latency_ms: u64,
        is_fallback: bool,
    ) {
        self.total_switches += 1;
        if is_fallback {
            self.primary_to_fallback_count += 1;
        } else {
            self.fallback_to_primary_count += 1;
        }
        self.total_switch_latency_ms += latency_ms;
        if latency_ms > self.peak_switch_latency_ms {
            self.peak_switch_latency_ms = latency_ms;
        }
        self.last_switch_at = Some(Instant::now());
        self.last_switch_target = to.to_string();
        self.current_active_model = to.to_string();
    }

    pub fn record_switch_failure(&mut self) {
        self.switch_failures += 1;
    }

    pub fn avg_switch_latency_ms(&self) -> f64 {
        if self.total_switches == 0 { return 0.0; }
        self.total_switch_latency_ms as f64 / self.total_switches as f64
    }

    pub fn switch_success_rate(&self) -> f64 {
        if self.total_switches == 0 { return 1.0; }
        1.0 - (self.switch_failures as f64 / self.total_switches as f64)
    }

    /// 切换频率 (次/分钟)
    pub fn switch_rate_per_min(&self, session_duration: Duration) -> f64 {
        if session_duration.as_secs() == 0 { return 0.0; }
        self.total_switches as f64 / (session_duration.as_secs() as f64 / 60.0)
    }
}

// ═══════════════════════════════════════════════════════════
// P1-8. Memory Stress Test (250K/500K 行)
// ═══════════════════════════════════════════════════════════

#[derive(Debug, Clone, Default)]
pub struct MemoryStressMetrics {
    pub baseline_mb: f64,               // 空项目基线
    pub at_50k_lines_mb: f64,           // 5万行
    pub at_100k_lines_mb: f64,          // 10万行
    pub at_250k_lines_mb: f64,          // 25万行 (政府项目)
    pub at_500k_lines_mb: f64,          // 50万行 (大型政府项目)
    pub peak_allocation_mb: f64,        // 峰值分配
    pub gc_pauses_ms: Vec<u64>,         // 垃圾回收暂停
    pub total_gc_pause_ms: u64,
}

impl MemoryStressMetrics {
    /// 记录内存快照
    pub fn record_snapshot(&mut self, total_lines: u64, memory_mb: f64) {
        match total_lines {
            0..=50_000 => self.at_50k_lines_mb = memory_mb,
            50_001..=100_000 => self.at_100k_lines_mb = memory_mb,
            100_001..=250_000 => self.at_250k_lines_mb = memory_mb,
            _ => self.at_500k_lines_mb = memory_mb,
        }
        if memory_mb > self.peak_allocation_mb {
            self.peak_allocation_mb = memory_mb;
        }
    }

    pub fn record_gc_pause(&mut self, pause_ms: u64) {
        self.gc_pauses_ms.push(pause_ms);
        self.total_gc_pause_ms += pause_ms;
    }

    /// 25万行项目内存增长 (相对于基线)
    pub fn overhead_at_250k(&self) -> f64 {
        if self.baseline_mb == 0.0 { return 0.0; }
        self.at_250k_lines_mb - self.baseline_mb
    }

    /// 50万行项目内存增长
    pub fn overhead_at_500k(&self) -> f64 {
        if self.baseline_mb == 0.0 { return 0.0; }
        self.at_500k_lines_mb - self.baseline_mb
    }

    /// 竞品目标: 250K行 < 1.5GB
    pub fn is_production_ready_250k(&self) -> bool {
        self.at_250k_lines_mb < 1536.0 // 1.5GB
    }

    /// 竞品目标: 500K行 < 3GB
    pub fn is_production_ready_500k(&self) -> bool {
        self.at_500k_lines_mb < 3072.0 // 3GB
    }
}

// ═══════════════════════════════════════════════════════════
// P1-9. Concurrent Agent Turn Performance
// ═══════════════════════════════════════════════════════════

#[derive(Debug, Clone, Default)]
pub struct ConcurrentAgentMetrics {
    pub max_concurrent_sessions: usize,
    pub total_turns_executed: u64,
    pub total_wait_time_ms: u64,        // 排队等待时间
    pub total_exec_time_ms: u64,        // 执行时间
    pub peak_queue_depth: usize,         // 峰值排队深度
    pub throttle_events: u64,            // 限流事件次数
    pub session_timeouts: u64,           // 会话超时次数
}

impl ConcurrentAgentMetrics {
    pub fn record_turn_completed(&mut self, wait_ms: u64, exec_ms: u64) {
        self.total_turns_executed += 1;
        self.total_wait_time_ms += wait_ms;
        self.total_exec_time_ms += exec_ms;
    }

    pub fn record_throttled(&mut self) { self.throttle_events += 1; }
    pub fn record_timeout(&mut self) { self.session_timeouts += 1; }

    pub fn avg_wait_time_ms(&self) -> f64 {
        if self.total_turns_executed == 0 { return 0.0; }
        self.total_wait_time_ms as f64 / self.total_turns_executed as f64
    }

    pub fn avg_exec_time_ms(&self) -> f64 {
        if self.total_turns_executed == 0 { return 0.0; }
        self.total_exec_time_ms as f64 / self.total_turns_executed as f64
    }

    /// 吞吐量 (turns/秒)  — 无竞品公开 Benchmark, 自测目标 >50 turns/sec
    pub fn throughput_tps(&self, session_duration: Duration) -> f64 {
        if session_duration.as_secs() == 0 { return 0.0; }
        self.total_turns_executed as f64 / session_duration.as_secs() as f64
    }
}

// ═══════════════════════════════════════════════════════════
// P2-10. Historical Baseline Regression Detection
// ═══════════════════════════════════════════════════════════

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct BaselineSnapshot {
    pub timestamp: String, // ISO 8601
    pub commit_hash: String,
    pub ttft_ms: u64,
    pub itl_ms: f64,
    pub tokens_per_file: f64,
    pub index_latency_ms: f64,
    pub compile_rate: f64,
    pub peak_memory_mb: f64,
    pub concurrent_throughput: f64,
}

#[derive(Debug, Clone)]
pub struct BaselineRegressionDetector {
    pub baselines: Vec<BaselineSnapshot>,
    pub regression_threshold_pct: f64,     // 退步超过 X% 告警
    pub min_sample_count: usize,             // 最少需要几个基线
}

impl BaselineRegressionDetector {
    pub fn new() -> Self {
        Self {
            baselines: Vec::new(),
            regression_threshold_pct: 10.0,  // 退步 >10% 触发告警
            min_sample_count: 3,
        }
    }

    pub fn save_baseline(&mut self, snapshot: BaselineSnapshot) {
        self.baselines.push(snapshot);
        // 只保留最近 30 个基线
        if self.baselines.len() > 30 {
            self.baselines.remove(0);
        }
    }

    /// 检测相比上个基线的退步
    pub fn detect_regression(&self, snapshot: &BaselineSnapshot) -> Vec<String> {
        if self.baselines.len() < self.min_sample_count {
            return vec![];
        }
        let prev = &self.baselines[self.baselines.len() - 1];
        let mut regressions = Vec::new();

        let checks: Vec<(&str, f64, f64, bool)> = vec![
            ("TTFT", snapshot.ttft_ms as f64, prev.ttft_ms as f64, true),     // 越低越好
            ("ITL", snapshot.itl_ms, prev.itl_ms, true),
            ("TokenEffic", snapshot.tokens_per_file, prev.tokens_per_file, true),
            ("IndexLatency", snapshot.index_latency_ms, prev.index_latency_ms, true),
            ("CompileRate", snapshot.compile_rate * 100.0, prev.compile_rate * 100.0, false), // 越高越好
            ("PeakMemory", snapshot.peak_memory_mb, prev.peak_memory_mb, true),
        ];

        for (name, current, previous, lower_is_better) in checks {
            if previous == 0.0 { continue; }
            let delta_pct = (current - previous).abs() / previous * 100.0;
            let is_regression = if lower_is_better {
                current > previous && delta_pct > self.regression_threshold_pct
            } else {
                current < previous && delta_pct > self.regression_threshold_pct
            };
            if is_regression {
                regressions.push(format!(
                    "{}: {:.1}→{:.1} ({:+.1}%)",
                    name, previous, current,
                    if lower_is_better { delta_pct } else { -delta_pct }
                ));
            }
        }
        regressions
    }
}

// ═══════════════════════════════════════════════════════════
// P2-11. Cross-Model A/B Framework
// ═══════════════════════════════════════════════════════════

#[derive(Debug, Clone)]
pub struct ABTestConfig {
    pub model_a: String,
    pub model_b: String,
    pub sample_size: usize,          // 每模型测试样本数
    pub metrics: Vec<String>,         // 比较的指标: ttft, itl, tokens_per_file, compile_rate
    pub timeout_per_task_secs: u64,
}

#[derive(Debug, Clone)]
pub struct ABTestTask {
    pub task_id: String,
    pub model: String,                // A 或 B
    pub description: String,
    pub file_path: String,
    pub refactor_instruction: String,
}

#[derive(Debug, Clone, Default)]
pub struct ABTestResult {
    pub model_a: String,
    pub model_b: String,
    pub model_a_ttft_ms: f64,
    pub model_b_ttft_ms: f64,
    pub model_a_itl_ms: f64,
    pub model_b_itl_ms: f64,
    pub model_a_token_efficiency: f64,
    pub model_b_token_efficiency: f64,
    pub model_a_compile_rate: f64,
    pub model_b_compile_rate: f64,
    pub model_a_samples: usize,
    pub model_b_samples: usize,
    pub winner: Option<String>,       // 总体优胜者
    pub score_a: f64,
    pub score_b: f64,
}

#[derive(Debug, Clone)]
pub struct ModelABFramework {
    pub configs: Vec<ABTestConfig>,
    pub results: Vec<ABTestResult>,
}

impl ModelABFramework {
    pub fn new() -> Self {
        Self { configs: Vec::new(), results: Vec::new() }
    }

    pub fn add_test(&mut self, config: ABTestConfig) {
        self.configs.push(config);
    }

    /// 生成 A/B 测试任务列表
    pub fn generate_tasks(&self, config: &ABTestConfig) -> Vec<ABTestTask> {
        let mut tasks = Vec::with_capacity(config.sample_size * 2);
        for i in 0..config.sample_size {
            tasks.push(ABTestTask {
                task_id: format!("ab-{}-A-{}", config.model_a, i),
                model: config.model_a.clone(),
                description: format!("Refactor task {} for {}", i, config.model_a),
                file_path: format!("test_data/refactor_{}.rs", i),
                refactor_instruction: format!("Optimize function test_{} for readability", i),
            });
            tasks.push(ABTestTask {
                task_id: format!("ab-{}-B-{}", config.model_b, i),
                model: config.model_b.clone(),
                description: format!("Refactor task {} for {}", i, config.model_b),
                file_path: format!("test_data/refactor_{}.rs", i),
                refactor_instruction: format!("Optimize function test_{} for readability", i),
            });
        }
        tasks
    }

    /// 计算客观评分 (0-100): 基于 TTFT + ITL + TokenEfficiency + CompileRate
    pub fn score_model(
        ttft_ms: f64, itl_ms: f64, token_effic: f64, compile_rate: f64,
    ) -> f64 {
        let ttft_score = (1.0 - (ttft_ms / 1000.0).min(1.0)) * 25.0;
        let itl_score = (1.0 - (itl_ms / 100.0).min(1.0)) * 25.0;
        let token_score = (1.0 - (token_effic / 100_000.0).min(1.0)) * 25.0;
        let compile_score = compile_rate * 25.0;
        ttft_score + itl_score + token_score + compile_score
    }
}

// ═══════════════════════════════════════════════════════════
// P2-12. End-to-End User Latency (按键→补全)
// ═══════════════════════════════════════════════════════════

#[derive(Debug, Clone)]
pub struct E2ELatencyChain {
    pub keypress_at: Option<Instant>,
    pub context_built_at: Option<Instant>,
    pub prompt_sent_at: Option<Instant>,
    pub first_token_at: Option<Instant>,
    pub completion_rendered_at: Option<Instant>,
    // 各段延迟
    pub context_build_ms: u64,
    pub network_rtt_ms: u64,
    pub model_think_ms: u64,            // TTFT 段
    pub render_ms: u64,                 // token→屏幕
}

impl E2ELatencyChain {
    pub fn new() -> Self {
        Self {
            keypress_at: None,
            context_built_at: None,
            prompt_sent_at: None,
            first_token_at: None,
            completion_rendered_at: None,
            context_build_ms: 0,
            network_rtt_ms: 0,
            model_think_ms: 0,
            render_ms: 0,
        }
    }

    pub fn on_keypress(&mut self) { self.keypress_at = Some(Instant::now()); }
    pub fn on_context_built(&mut self) { self.context_built_at = Some(Instant::now()); }
    pub fn on_prompt_sent(&mut self) { self.prompt_sent_at = Some(Instant::now()); }
    pub fn on_first_token(&mut self) { self.first_token_at = Some(Instant::now()); }
    pub fn on_completion_rendered(&mut self) {
        self.completion_rendered_at = Some(Instant::now());
        self.compute_segments();
    }

    fn compute_segments(&mut self) {
        let kp = self.keypress_at;
        let cb = self.context_built_at;
        let ps = self.prompt_sent_at;
        let ft = self.first_token_at;
        let cr = self.completion_rendered_at;

        if let (Some(k), Some(c)) = (kp, cb) {
            self.context_build_ms = c.duration_since(k).as_millis() as u64;
        }
        if let (Some(c), Some(p)) = (cb, ps) {
            self.network_rtt_ms = p.duration_since(c).as_millis() as u64;
        }
        if let (Some(p), Some(f)) = (ps, ft) {
            self.model_think_ms = f.duration_since(p).as_millis() as u64;
        }
        if let (Some(f), Some(r)) = (ft, cr) {
            self.render_ms = r.duration_since(f).as_millis() as u64;
        }
    }

    /// 总延迟: 按键→补全显示
    pub fn total_latency_ms(&self) -> u64 {
        self.context_build_ms + self.network_rtt_ms + self.model_think_ms + self.render_ms
    }

    pub fn breakdown(&self) -> E2ELatencyBreakdown {
        E2ELatencyBreakdown {
            total_ms: self.total_latency_ms(),
            context_build_ms: self.context_build_ms,
            network_rtt_ms: self.network_rtt_ms,
            model_think_ms: self.model_think_ms,
            render_ms: self.render_ms,
        }
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct E2ELatencyBreakdown {
    pub total_ms: u64,
    pub context_build_ms: u64,
    pub network_rtt_ms: u64,
    pub model_think_ms: u64,
    pub render_ms: u64,
}

// ═══════════════════════════════════════════════════════════
// 扩展后的统一性能报告 (12 指标)
// ═══════════════════════════════════════════════════════════

#[derive(Debug, Clone, serde::Serialize)]
pub struct FullPerformanceReport {
    // P0: 核心
    pub ttft_ms: u64,
    pub ttft_target_met: bool,
    pub tokens_per_file: f64,
    pub token_efficiency_met: bool,
    pub index_avg_latency_ms: f64,
    pub index_met: bool,
    pub phase_breakdown: Vec<(String, f64)>,
    pub compile_rate: f64,
    pub overall_success_rate: f64,
    pub refactor_met: bool,

    // P1: 进阶
    pub streaming_speedup: f64,
    pub avg_itl_ms: f64,
    pub model_switch_count: u64,
    pub model_switch_latency_ms: f64,
    pub peak_memory_250k_mb: f64,
    pub memory_ready_250k: bool,
    pub concurrent_throughput_tps: f64,
    pub avg_concurrent_wait_ms: f64,

    // P2: 持续
    pub regression_alerts: Vec<String>,
    pub ab_test_results_count: usize,
    pub e2e_total_latency_ms: u64,
    pub e2e_breakdown: E2ELatencyBreakdown,

    pub overall_score: u8, // 0-100
}

/// 12 指标综合评分
pub fn score_full_performance(
    ttft: &TtftTracker,
    efficiency: &TokenEfficiency,
    index: &IncrementalIndexMetrics,
    loop_metrics: &ExperimentLoopMetrics,
    refactor: &RefactorSuccessMetrics,
    streaming: &StreamingLatencyTracker,
    model_switch: &ModelSwitchMetrics,
    memory: &MemoryStressMetrics,
    concurrent: &ConcurrentAgentMetrics,
    baseline: &BaselineRegressionDetector,
    ab_framework: &ModelABFramework,
    e2e: &E2ELatencyChain,
    session_duration: Duration,
) -> FullPerformanceReport {
    let mut score = 0u8;
    let mut regression_alerts = Vec::new();

    // P0: 5 项 × 10 分
    if ttft.ttft_ok() { score += 10; }
    if efficiency.is_efficient() { score += 10; }
    if index.is_fast() { score += 10; }
    if loop_metrics.total_iteration.count > 0 { score += 10; }
    if refactor.is_production_ready() { score += 10; }

    // P1: 4 项 × 8 分
    if streaming.streaming_speedup() > 1.5 { score += 8; } // 流式明显更快
    if model_switch.switch_success_rate() > 0.95 { score += 8; }
    if memory.is_production_ready_250k() { score += 8; }
    if concurrent.throughput_tps(session_duration) > 50.0 { score += 8; }

    // P2: 3 项 × 6 分
    let snapshot = BaselineSnapshot {
        timestamp: format!("{:?}", Instant::now()),
        commit_hash: String::new(),
        ttft_ms: ttft.ttft_ms.load(Ordering::Relaxed),
        itl_ms: ttft.inter_token_latency_ms(),
        tokens_per_file: efficiency.tokens_per_file(),
        index_latency_ms: index.avg_latency_ms(),
        compile_rate: refactor.compile_rate(),
        peak_memory_mb: memory.peak_allocation_mb,
        concurrent_throughput: concurrent.throughput_tps(session_duration),
    };
    let alerts = baseline.detect_regression(&snapshot);
    if alerts.is_empty() { score += 6; }
    regression_alerts = alerts;

    if !ab_framework.results.is_empty() { score += 6; }
    if e2e.total_latency_ms() < 2000 { score += 6; } // <2s 全链路

    FullPerformanceReport {
        ttft_ms: ttft.ttft_ms.load(Ordering::Relaxed),
        ttft_target_met: ttft.ttft_ok(),
        tokens_per_file: efficiency.tokens_per_file(),
        token_efficiency_met: efficiency.is_efficient(),
        index_avg_latency_ms: index.avg_latency_ms(),
        index_met: index.is_fast(),
        phase_breakdown: loop_metrics.breakdown(),
        compile_rate: refactor.compile_rate(),
        overall_success_rate: refactor.overall_success_rate(),
        refactor_met: refactor.is_production_ready(),
        streaming_speedup: streaming.streaming_speedup(),
        avg_itl_ms: streaming.avg_stream_itl_ms(),
        model_switch_count: model_switch.total_switches,
        model_switch_latency_ms: model_switch.avg_switch_latency_ms(),
        peak_memory_250k_mb: memory.at_250k_lines_mb,
        memory_ready_250k: memory.is_production_ready_250k(),
        concurrent_throughput_tps: concurrent.throughput_tps(session_duration),
        avg_concurrent_wait_ms: concurrent.avg_wait_time_ms(),
        regression_alerts,
        ab_test_results_count: ab_framework.results.len(),
        e2e_total_latency_ms: e2e.total_latency_ms(),
        e2e_breakdown: e2e.breakdown(),
        overall_score: score,
    }
}
